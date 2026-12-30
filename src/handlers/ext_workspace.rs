//! ext-workspace: lets a panel such as Waybar's `ext/workspaces` list the
//! desktops with the current one marked, and switch to another.
//!
//! Smithay has no helper for this protocol, so its three interfaces are
//! implemented here. All outputs share the desktops, so every client gets
//! one workspace group with all its outputs in it. The nine desktops are
//! fixed, but only [`Desktops::choices`](crate::desktops::Desktops::choices)
//! are listed, so workspaces come and go as desktops fill and empty.
//!
//! Clients may destroy the objects they are told about at any time. Nothing
//! here checks for that before sending an event, since wayland-server drops
//! events to, or naming, a destroyed object.

use std::time::{Duration, Instant};

use smithay::reexports::{
    calloop::{
        RegistrationToken,
        timer::{TimeoutAction, Timer},
    },
    wayland_protocols::ext::workspace::v1::server::{
        ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1, GroupCapabilities},
        ext_workspace_handle_v1::{
            self, ExtWorkspaceHandleV1, State as WorkspaceState, WorkspaceCapabilities,
        },
        ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
    },
    wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
        backend::ClientId, protocol::wl_output::WlOutput,
    },
};
use tracing::{debug, warn};

use crate::{desktops::Desktop, state::State};

const VERSION: u32 = 1;

/// How often clients may switch desktop. Far above the pace of clicks, but it
/// keeps a client that sends many requests from flooding the windows it hides
/// and shows with events until their buffers overflow and they are
/// disconnected.
const SWITCH_INTERVAL: Duration = Duration::from_millis(50);

/// The clients listening, and the switch they asked for.
#[derive(Debug, Default)]
pub struct ExtWorkspaceState {
    managers: Vec<Manager>,
    /// Waits for [`State::carry_out_workspace_requests`].
    request: SwitchRequest,
    /// Wakes the loop when the next switch is due.
    timer: Option<RegistrationToken>,
}

impl ExtWorkspaceState {
    pub fn new(dh: &DisplayHandle) -> Self {
        dh.create_global::<State, ExtWorkspaceManagerV1, _>(VERSION, ());
        Self::default()
    }

    fn manager(&mut self, manager: &ExtWorkspaceManagerV1) -> Option<&mut Manager> {
        self.managers.iter_mut().find(|m| &m.manager == manager)
    }

    fn forget(&mut self, manager: &ExtWorkspaceManagerV1) {
        self.managers.retain(|m| &m.manager != manager);
    }
}

/// One bound manager and what it was told.
#[derive(Debug)]
struct Manager {
    manager: ExtWorkspaceManagerV1,
    group: ExtWorkspaceGroupHandleV1,
    /// The client's own `wl_output` objects the group has entered.
    outputs: Vec<WlOutput>,
    workspaces: Vec<Workspace>,
    batch: Batch,
}

/// A desktop as one manager sees it. The entry stays while the desktop is
/// listed, even if the client has destroyed the handle, so that the desktop
/// is not announced to it a second time.
#[derive(Debug)]
struct Workspace {
    desktop: Desktop,
    active: bool,
    handle: ExtWorkspaceHandleV1,
}

/// What a client asks for between two commits. Only one desktop can be
/// shown, so of several activated ones the last wins.
#[derive(Debug, Default)]
struct Batch(Option<Desktop>);

impl Batch {
    fn activate(&mut self, desktop: Desktop) {
        self.0 = Some(desktop);
    }

    /// Ends the batch and returns the desktop to show, if any.
    fn commit(&mut self) -> Option<Desktop> {
        self.0.take()
    }
}

/// The newest committed switch of all clients, and when the last one was
/// carried out.
#[derive(Debug, Default)]
struct SwitchRequest {
    waiting: Option<Desktop>,
    last: Option<Instant>,
}

impl SwitchRequest {
    /// Waits with `desktop`, instead of any other waiting.
    fn ask(&mut self, desktop: Desktop) {
        self.waiting = Some(desktop);
    }

    /// When the next switch may happen, or `None` if it may now.
    fn due(&self, now: Instant) -> Option<Instant> {
        let due = self.last? + SWITCH_INTERVAL;
        (due > now).then_some(due)
    }

    /// The desktop to switch to at `now`, which starts the next interval.
    fn take(&mut self, now: Instant) -> Option<Desktop> {
        let desktop = self.waiting.take()?;
        self.last = Some(now);
        Some(desktop)
    }
}

/// A difference between the desktops a client was told about and the
/// present ones.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Change {
    Remove(Desktop),
    Add { desktop: Desktop, active: bool },
    SetActive { desktop: Desktop, active: bool },
}

/// What to tell a client that knows the desktops in `sent`, each with
/// whether it was the current one, now that `listed` are and `current` is.
fn changes(sent: &[(Desktop, bool)], listed: &[Desktop], current: Desktop) -> Vec<Change> {
    let removed = sent
        .iter()
        .filter(|(desktop, _)| !listed.contains(desktop))
        .map(|&(desktop, _)| Change::Remove(desktop));
    let present = listed.iter().filter_map(|&desktop| {
        let active = desktop == current;
        match sent.iter().find(|&&(known, _)| known == desktop) {
            None => Some(Change::Add { desktop, active }),
            Some(&(_, was_active)) if was_active != active => {
                Some(Change::SetActive { desktop, active })
            }
            Some(_) => None,
        }
    });
    removed.chain(present).collect()
}

impl Manager {
    /// Creates the group and announces it. Its outputs and the workspaces
    /// follow with [`Self::refresh`].
    fn new(manager: ExtWorkspaceManagerV1, client: &Client, dh: &DisplayHandle) -> Option<Self> {
        let group = client
            .create_resource::<ExtWorkspaceGroupHandleV1, (), State>(dh, manager.version(), ())
            .inspect_err(|err| warn!(%err, "failed to create a workspace group"))
            .ok()?;
        manager.workspace_group(&group);
        group.capabilities(GroupCapabilities::empty());
        Some(Self {
            manager,
            group,
            outputs: Vec::new(),
            workspaces: Vec::new(),
            batch: Batch::default(),
        })
    }

    /// Tells the client what is new since the last time.
    fn refresh(
        &mut self,
        client: &Client,
        dh: &DisplayHandle,
        outputs: Vec<WlOutput>,
        listed: &[Desktop],
        current: Desktop,
    ) {
        // One the client released needs no `output_leave`.
        self.outputs.retain(|output| output.is_alive());
        let sent: Vec<(Desktop, bool)> = self
            .workspaces
            .iter()
            .map(|workspace| (workspace.desktop, workspace.active))
            .collect();
        let changes = changes(&sent, listed, current);
        if outputs == self.outputs && changes.is_empty() {
            return;
        }
        self.send_outputs(outputs);
        for change in changes {
            match change {
                Change::Remove(desktop) => self.remove(desktop),
                Change::Add { desktop, active } => self.add(client, dh, desktop, active),
                Change::SetActive { desktop, active } => self.set_active(desktop, active),
            }
        }
        self.manager.done();
    }

    fn send_outputs(&mut self, outputs: Vec<WlOutput>) {
        for output in self.outputs.iter().filter(|o| !outputs.contains(o)) {
            self.group.output_leave(output);
        }
        for output in outputs.iter().filter(|o| !self.outputs.contains(o)) {
            self.group.output_enter(output);
        }
        self.outputs = outputs;
    }

    fn add(&mut self, client: &Client, dh: &DisplayHandle, desktop: Desktop, active: bool) {
        let version = self.manager.version();
        let handle =
            match client.create_resource::<ExtWorkspaceHandleV1, (), State>(dh, version, ()) {
                Ok(handle) => handle,
                Err(err) => {
                    warn!(%err, "failed to list a desktop");
                    return;
                }
            };
        let number = desktop.number().to_string();
        self.manager.workspace(&handle);
        handle.id(number.clone());
        handle.name(number);
        handle.coordinates(encode_coordinate(desktop));
        handle.state(workspace_state(active));
        handle.capabilities(WorkspaceCapabilities::Activate);
        self.group.workspace_enter(&handle);
        self.workspaces.push(Workspace {
            desktop,
            active,
            handle,
        });
    }

    fn remove(&mut self, desktop: Desktop) {
        self.workspaces.retain(|workspace| {
            if workspace.desktop == desktop {
                // In this order: only a workspace in no group may go away.
                self.group.workspace_leave(&workspace.handle);
                workspace.handle.removed();
            }
            workspace.desktop != desktop
        });
    }

    fn set_active(&mut self, desktop: Desktop, active: bool) {
        for workspace in &mut self.workspaces {
            if workspace.desktop == desktop {
                workspace.active = active;
                workspace.handle.state(workspace_state(active));
            }
        }
    }
}

impl State {
    /// Tells the clients about desktops that were listed or no longer are, a
    /// switch, and outputs that came or went. Run after each dispatch, so
    /// nothing that changes any of these has to remember the panel, and a
    /// `wl_output` bound after the manager is found too.
    pub fn refresh_workspaces(&mut self) {
        if self.ext_workspace.managers.is_empty() {
            return;
        }
        let listed = self.desktops.choices();
        let current = self.desktops.current();
        for manager in &mut self.ext_workspace.managers {
            // `None` once the client has disconnected.
            let Some(client) = manager.manager.client() else {
                continue;
            };
            let outputs = self
                .space
                .outputs()
                .flat_map(|output| output.client_outputs(&client))
                .collect();
            manager.refresh(&client, &self.display_handle, outputs, &listed, current);
        }
    }

    /// Switches to the desktop a client asked for last, or waits for a timer
    /// if one did less than [`SWITCH_INTERVAL`] ago. Run after each dispatch.
    pub fn carry_out_workspace_requests(&mut self) {
        if self.ext_workspace.request.waiting.is_none() {
            return;
        }
        if self.workspace_requests_blocked() {
            self.ext_workspace.request.waiting = None;
            return;
        }
        let now = Instant::now();
        if let Some(due) = self.ext_workspace.request.due(now) {
            self.wake_for_workspace_requests(due);
            return;
        }
        if let Some(desktop) = self.ext_workspace.request.take(now) {
            debug!(
                desktop = desktop.number(),
                "desktop activated by a workspace client"
            );
            self.switch_desktop(desktop);
        }
    }

    /// While the screen is locked or a dialog has the input, and while the
    /// screenshot overlay selects windows on a frozen picture, which a switch
    /// underneath would make stale.
    fn workspace_requests_blocked(&self) -> bool {
        self.is_locked() || self.end_session.is_modal() || self.screenshot_overlay_open()
    }

    fn wake_for_workspace_requests(&mut self, due: Instant) {
        // One already waiting wakes the loop at `due` or before, and then
        // this runs again.
        if self.ext_workspace.timer.is_some() {
            return;
        }
        // Nothing to do in the callback: the request is carried out after
        // the dispatch that runs it.
        let inserted = self
            .loop_handle
            .insert_source(Timer::from_deadline(due), |_, _, state| {
                state.ext_workspace.timer = None;
                TimeoutAction::Drop
            });
        match inserted {
            Ok(token) => self.ext_workspace.timer = Some(token),
            Err(err) => warn!(%err, "failed to schedule a desktop switch"),
        }
    }
}

fn workspace_state(active: bool) -> WorkspaceState {
    if active {
        WorkspaceState::Active
    } else {
        WorkspaceState::empty()
    }
}

/// The desktop's place in the row of desktops as a Wayland array: one 32-bit
/// integer in native byte order.
fn encode_coordinate(desktop: Desktop) -> Vec<u8> {
    (desktop.number() as u32).to_ne_bytes().to_vec()
}

impl GlobalDispatch<ExtWorkspaceManagerV1, ()> for State {
    /// Hidden from sandboxed clients.
    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::security::is_privileged(&client)
    }

    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        client: &Client,
        resource: New<ExtWorkspaceManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        if let Some(manager) = Manager::new(manager, client, dh) {
            state.ext_workspace.managers.push(manager);
        }
        // Not left for after the dispatch: a client that asks for a
        // roundtrip right after binding expects the desktops before its end.
        state.refresh_workspaces();
    }
}

impl Dispatch<ExtWorkspaceManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ExtWorkspaceManagerV1,
        request: ext_workspace_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_workspace_manager_v1::Request::Commit => {
                let committed = state
                    .ext_workspace
                    .manager(manager)
                    .and_then(|m| m.batch.commit());
                if let Some(desktop) = committed
                    && !state.workspace_requests_blocked()
                {
                    state.ext_workspace.request.ask(desktop);
                }
            }
            ext_workspace_manager_v1::Request::Stop => {
                // The client still has to destroy the group and the
                // workspaces, which do nothing any more.
                state.ext_workspace.forget(manager);
                // Destroys the manager too.
                manager.finished();
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, manager: &ExtWorkspaceManagerV1, _data: &()) {
        state.ext_workspace.forget(manager);
    }
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ()> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _group: &ExtWorkspaceGroupHandleV1,
        _request: ext_workspace_group_handle_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        // Only `create_workspace`, which is not among the capabilities, and
        // `destroy`.
    }
}

impl Dispatch<ExtWorkspaceHandleV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        handle: &ExtWorkspaceHandleV1,
        request: ext_workspace_handle_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        // The other requests are not among the capabilities.
        let ext_workspace_handle_v1::Request::Activate = request else {
            return;
        };
        // The handle of a desktop no longer listed, or of a stopped manager,
        // is in no list and does nothing, even if the desktop has been
        // listed again since with another handle.
        for manager in &mut state.ext_workspace.managers {
            if let Some(workspace) = manager.workspaces.iter().find(|w| &w.handle == handle) {
                manager.batch.activate(workspace.desktop);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desktop(number: u8) -> Desktop {
        Desktop::from_number(number).unwrap()
    }

    /// The changes for a client that was told about the desktops `sent`,
    /// with `was` the current one, now that `listed` are, with `current`.
    fn changes_from(sent: &[u8], was: u8, listed: &[u8], current: u8) -> Vec<Change> {
        let sent: Vec<_> = sent.iter().map(|&n| (desktop(n), n == was)).collect();
        let listed: Vec<_> = listed.iter().map(|&n| desktop(n)).collect();
        changes(&sent, &listed, desktop(current))
    }

    fn add(number: u8, active: bool) -> Change {
        let desktop = desktop(number);
        Change::Add { desktop, active }
    }

    fn set_active(number: u8, active: bool) -> Change {
        let desktop = desktop(number);
        Change::SetActive { desktop, active }
    }

    fn remove(number: u8) -> Change {
        Change::Remove(desktop(number))
    }

    #[test]
    fn a_new_client_is_told_every_desktop() {
        assert_eq!(
            changes_from(&[], 1, &[1, 2], 1),
            [add(1, true), add(2, false)]
        );
    }

    #[test]
    fn nothing_new_gives_no_changes() {
        assert_eq!(changes_from(&[1, 2, 5], 2, &[1, 2, 5], 2), []);
    }

    #[test]
    fn a_switch_between_used_desktops_changes_two_states() {
        assert_eq!(
            changes_from(&[1, 2, 3], 1, &[1, 2, 3], 2),
            [set_active(1, false), set_active(2, true)]
        );
    }

    #[test]
    fn a_switch_to_the_listed_empty_desktop_lists_the_next_one() {
        // Desktop 1 has a window.
        assert_eq!(
            changes_from(&[1, 2], 1, &[1, 2, 3], 2),
            [set_active(1, false), set_active(2, true), add(3, false)]
        );
    }

    #[test]
    fn a_switch_to_an_unlisted_desktop_and_back() {
        // Desktop 1 has a window.
        assert_eq!(
            changes_from(&[1, 2], 1, &[1, 2, 5], 5),
            [set_active(1, false), add(5, true)]
        );
        assert_eq!(
            changes_from(&[1, 2, 5], 5, &[1, 2], 1),
            [remove(5), set_active(1, true)]
        );
    }

    #[test]
    fn a_window_moved_to_an_unused_desktop_lists_it() {
        assert_eq!(changes_from(&[1, 2], 1, &[1, 2, 7], 1), [add(7, false)]);
    }

    #[test]
    fn using_the_last_empty_desktop_adds_nothing() {
        let all = [1, 2, 3, 4, 5, 6, 7, 8, 9];
        assert_eq!(
            changes_from(&all, 1, &all, 9),
            [set_active(1, false), set_active(9, true)]
        );
    }

    #[test]
    fn the_last_activated_desktop_of_a_batch_wins() {
        let mut batch = Batch::default();
        assert_eq!(batch.commit(), None);
        batch.activate(desktop(2));
        batch.activate(desktop(3));
        assert_eq!(batch.commit(), Some(desktop(3)));
        assert_eq!(batch.commit(), None);
    }

    #[test]
    fn the_newest_request_is_carried_out_once_per_interval() {
        let start = Instant::now();
        let mut request = SwitchRequest::default();
        assert_eq!(request.take(start), None);
        assert_eq!(request.due(start), None);

        request.ask(desktop(2));
        assert_eq!(request.take(start), Some(desktop(2)));
        assert_eq!(request.take(start), None);

        request.ask(desktop(3));
        request.ask(desktop(4));
        let soon = start + SWITCH_INTERVAL / 2;
        let due = start + SWITCH_INTERVAL;
        assert_eq!(request.due(soon), Some(due));
        assert_eq!(request.due(due), None);
        assert_eq!(request.take(due), Some(desktop(4)));
    }

    #[test]
    fn the_coordinate_is_the_desktop_number() {
        assert_eq!(encode_coordinate(desktop(9)), 9u32.to_ne_bytes());
    }
}
