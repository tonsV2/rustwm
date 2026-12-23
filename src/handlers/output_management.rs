//! wlr-output-management: lets display tools such as kanshi and wlr-randr
//! list the monitors and change their mode, position, scale and orientation
//! and turn them on and off.
//!
//! Smithay has no helper for this protocol, so its interfaces are implemented
//! here. A request is checked in [`crate::output_config`] and carried out in
//! [`crate::output_layout`].

use std::sync::{Arc, Mutex, PoisonError};

use smithay::{
    output::Mode,
    reexports::{
        wayland_protocols_wlr::output_management::v1::server::{
            zwlr_output_configuration_head_v1::{self, ZwlrOutputConfigurationHeadV1},
            zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
            zwlr_output_head_v1::{
                self, AdaptiveSyncState, EVT_ADAPTIVE_SYNC_SINCE, EVT_MAKE_SINCE, ZwlrOutputHeadV1,
            },
            zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
            zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
            backend::{ClientId, InvalidId},
        },
    },
};
use tracing::{info, warn};

use crate::{
    output_config::{self, Active, Head, HeadRequest, ModeRequest, Wanted},
    state::State,
};

const VERSION: u32 = 4;

/// The display tools listening, and what they were told.
#[derive(Debug, Default)]
pub struct OutputManagementState {
    managers: Vec<Manager>,
    /// The heads as every manager knows them.
    heads: Vec<Head>,
    /// Goes up with each change to `heads`. A configuration made for an
    /// earlier one is cancelled, since the tool did not know what it changes.
    serial: u32,
}

impl OutputManagementState {
    pub fn new(dh: &DisplayHandle) -> Self {
        dh.create_global::<State, ZwlrOutputManagerV1, _>(VERSION, ());
        Self::default()
    }

    /// Takes in how the outputs are now. Returns how they were when that is
    /// different.
    fn update(&mut self, heads: Vec<Head>) -> Option<Vec<Head>> {
        if heads == self.heads {
            return None;
        }
        self.serial = self.serial.wrapping_add(1);
        Some(std::mem::replace(&mut self.heads, heads))
    }
}

#[derive(Debug)]
struct Manager {
    resource: ZwlrOutputManagerV1,
    heads: Vec<AnnouncedHead>,
}

/// A head as one manager has it. It stays here after the client released it,
/// or it would be announced again.
#[derive(Debug)]
struct AnnouncedHead {
    name: String,
    resource: ZwlrOutputHeadV1,
    modes: Vec<(Mode, ZwlrOutputModeV1)>,
}

/// What a head object stands for.
pub struct HeadData {
    name: String,
}

/// What a mode object stands for.
pub struct ModeData {
    head: String,
    mode: Mode,
}

/// A configuration that a client is putting together.
#[derive(Debug)]
struct Configuration {
    serial: u32,
    /// It was applied or tested, which can be done once.
    used: bool,
    requests: Vec<HeadRequest>,
}

#[derive(Clone)]
pub struct ConfigurationData(Arc<Mutex<Configuration>>);

pub struct ConfigurationHeadData {
    configuration: ConfigurationData,
    head: String,
}

impl ConfigurationData {
    fn with<T>(&self, f: impl FnOnce(&mut Configuration) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Manager {
    fn announce(&mut self, dh: &DisplayHandle, head: &Head) -> Result<(), InvalidId> {
        let Some(client) = self.resource.client() else {
            return Ok(());
        };
        let version = self.resource.version();
        let resource = client.create_resource::<ZwlrOutputHeadV1, HeadData, State>(
            dh,
            version,
            HeadData {
                name: head.name.clone(),
            },
        )?;
        self.resource.head(&resource);
        resource.name(head.name.clone());
        resource.description(description(head));
        if head.size_mm != (0, 0) {
            resource.physical_size(head.size_mm.0, head.size_mm.1);
        }
        if version >= EVT_MAKE_SINCE {
            resource.make(head.identity.make.clone());
            resource.model(head.identity.model.clone());
            if let Some(serial) = &head.identity.serial {
                resource.serial_number(serial.clone());
            }
        }
        let mut modes = Vec::new();
        for &mode in &head.modes {
            let data = ModeData {
                head: head.name.clone(),
                mode,
            };
            let object =
                client.create_resource::<ZwlrOutputModeV1, ModeData, State>(dh, version, data)?;
            resource.mode(&object);
            object.size(mode.size.w, mode.size.h);
            object.refresh(mode.refresh);
            if head.preferred == Some(mode) {
                object.preferred();
            }
            modes.push((mode, object));
        }
        let announced = AnnouncedHead {
            name: head.name.clone(),
            resource,
            modes,
        };
        announced.send_changes(None, head.active);
        self.heads.push(announced);
        Ok(())
    }

    fn withdraw(&mut self, name: &str) {
        self.heads.retain(|head| {
            if head.name == name {
                for (_, mode) in &head.modes {
                    mode.finished();
                }
                head.resource.finished();
            }
            head.name != name
        });
    }
}

impl AnnouncedHead {
    /// Tells the client what differs from `old`, the settings it knows. The
    /// settings of a head that is off are not told.
    fn send_changes(&self, old: Option<Active>, new: Option<Active>) {
        let head = &self.resource;
        if old.is_some() != new.is_some() || new.is_none() {
            head.enabled(new.is_some().into());
        }
        let Some(new) = new else {
            return;
        };
        if old.is_none_or(|old| old.mode != new.mode) {
            let mode = self.modes.iter().find(|(mode, _)| *mode == new.mode);
            // The client may have released it.
            if let Some((_, mode)) = mode.filter(|(_, mode)| mode.is_alive()) {
                head.current_mode(mode);
            }
        }
        if old.is_none_or(|old| old.position != new.position) {
            head.position(new.position.0, new.position.1);
        }
        if old.is_none_or(|old| old.transform != new.transform) {
            head.transform(new.transform.into());
        }
        if old.is_none_or(|old| old.scale != new.scale) {
            head.scale(new.scale);
        }
        if old.is_none() && head.version() >= EVT_ADAPTIVE_SYNC_SINCE {
            head.adaptive_sync(AdaptiveSyncState::Disabled);
        }
    }
}

fn description(head: &Head) -> String {
    let identity = &head.identity;
    let serial = identity.serial.as_deref().unwrap_or_default();
    let monitor = format!("{} {} {serial}", identity.make, identity.model);
    format!("{} ({})", monitor.trim_end(), head.name)
}

/// Whether both are the same monitor, whose objects a client can keep.
fn same_monitor(a: &Head, b: &Head) -> bool {
    a.name == b.name
        && a.identity == b.identity
        && a.size_mm == b.size_mm
        && a.modes == b.modes
        && a.preferred == b.preferred
}

impl State {
    /// Tells the display tools what changed about the outputs. Run after each
    /// dispatch, so nothing that changes an output has to remember them.
    pub fn refresh_display_tools(&mut self) {
        if !self.output_management.managers.is_empty() {
            self.refresh_heads();
        }
    }

    fn refresh_heads(&mut self) {
        let heads = self.output_heads();
        let management = &mut self.output_management;
        let Some(old) = management.update(heads) else {
            return;
        };
        let kept = |head: &Head| old.iter().find(|old| same_monitor(old, head));
        for manager in &mut management.managers {
            for gone in &old {
                if !management.heads.iter().any(|head| same_monitor(gone, head)) {
                    manager.withdraw(&gone.name);
                }
            }
            for head in &management.heads {
                let Some(old) = kept(head) else {
                    if let Err(err) = manager.announce(&self.display_handle, head) {
                        warn!(%err, "failed to announce an output to a display tool");
                    }
                    continue;
                };
                let announced = manager.heads.iter().find(|a| a.name == head.name);
                if let Some(announced) = announced.filter(|_| old.active != head.active) {
                    announced.send_changes(old.active, head.active);
                }
            }
            manager.resource.done(management.serial);
        }
    }

    /// Applies or only tests a configuration, and tells the client how it
    /// went.
    fn use_configuration(
        &mut self,
        resource: &ZwlrOutputConfigurationV1,
        data: &ConfigurationData,
        apply: bool,
    ) {
        let (serial, requests, used) = data.with(|configuration| {
            let used = std::mem::replace(&mut configuration.used, true);
            (configuration.serial, configuration.requests.clone(), used)
        });
        if used {
            resource.post_error(
                zwlr_output_configuration_v1::Error::AlreadyUsed,
                "the configuration was already applied or tested",
            );
            return;
        }
        // The outputs may have changed earlier in this dispatch.
        self.refresh_heads();
        if serial != self.output_management.serial {
            info!("the outputs changed meanwhile; configuration cancelled");
            resource.cancelled();
            return;
        }
        let heads = &self.output_management.heads;
        let named = |head: &Head| requests.iter().any(|request| request.name == head.name);
        if let Some(missing) = heads.iter().find(|head| !named(head)) {
            resource.post_error(
                zwlr_output_configuration_v1::Error::UnconfiguredHead,
                format!("the configuration leaves out {}", missing.name),
            );
            return;
        }
        if !self.can_configure_outputs() {
            info!("another virtual terminal has the screen; configuration failed");
            resource.failed();
            return;
        }
        let stored = self.output_positions();
        let plan = output_config::plan(heads, &self.output_overrides, &stored, &requests);
        let succeeded = match plan {
            Ok(plan) => !apply || self.configure_outputs(plan),
            Err(refusal) => {
                info!(%refusal, "output configuration refused");
                false
            }
        };
        // The new state goes out first, so that it is there when the client
        // hears the result.
        self.refresh_heads();
        if succeeded {
            resource.succeeded();
        } else {
            resource.failed();
        }
    }
}

impl GlobalDispatch<ZwlrOutputManagerV1, ()> for State {
    /// Hidden from sandboxed clients.
    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::security::is_privileged(&client)
    }

    fn bind(
        state: &mut Self,
        dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwlrOutputManagerV1>,
        _data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let mut manager = Manager {
            resource: data_init.init(resource, ()),
            heads: Vec::new(),
        };
        // Nobody may have listened when they last changed.
        state.refresh_heads();
        for head in &state.output_management.heads {
            if let Err(err) = manager.announce(dh, head) {
                warn!(%err, "failed to announce an output to a display tool");
            }
        }
        manager.resource.done(state.output_management.serial);
        state.output_management.managers.push(manager);
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &ZwlrOutputManagerV1,
        request: zwlr_output_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            zwlr_output_manager_v1::Request::CreateConfiguration { id, serial } => {
                let configuration = Configuration {
                    serial,
                    used: false,
                    requests: Vec::new(),
                };
                data_init.init(id, ConfigurationData(Arc::new(Mutex::new(configuration))));
            }
            zwlr_output_manager_v1::Request::Stop => {
                let managers = &mut state.output_management.managers;
                managers.retain(|m| &m.resource != manager);
                manager.finished();
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, manager: &ZwlrOutputManagerV1, _data: &()) {
        let managers = &mut state.output_management.managers;
        managers.retain(|m| &m.resource != manager);
    }
}

impl Dispatch<ZwlrOutputHeadV1, HeadData> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _head: &ZwlrOutputHeadV1,
        _request: zwlr_output_head_v1::Request,
        _data: &HeadData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<ZwlrOutputModeV1, ModeData> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _mode: &ZwlrOutputModeV1,
        _request: zwlr_output_mode_v1::Request,
        _data: &ModeData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ConfigurationData> for State {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputConfigurationV1,
        request: zwlr_output_configuration_v1::Request,
        data: &ConfigurationData,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        use zwlr_output_configuration_v1::Request;

        match request {
            Request::EnableHead { id, head } => {
                let name = head_name(&head);
                data_init.init(
                    id,
                    ConfigurationHeadData {
                        configuration: data.clone(),
                        head: name.clone(),
                    },
                );
                add_request(resource, data, name, Some(Wanted::default()));
            }
            Request::DisableHead { head } => add_request(resource, data, head_name(&head), None),
            Request::Apply => state.use_configuration(resource, data, true),
            Request::Test => state.use_configuration(resource, data, false),
            _ => {}
        }
    }
}

fn head_name(head: &ZwlrOutputHeadV1) -> String {
    head.data::<HeadData>()
        .map(|data| data.name.clone())
        .unwrap_or_default()
}

fn add_request(
    resource: &ZwlrOutputConfigurationV1,
    data: &ConfigurationData,
    name: String,
    wanted: Option<Wanted>,
) {
    use zwlr_output_configuration_v1::Error;

    let error = data.with(|configuration| {
        if configuration.used {
            return Some((Error::AlreadyUsed, "the configuration was already used"));
        }
        if configuration.requests.iter().any(|r| r.name == name) {
            return Some((
                Error::AlreadyConfiguredHead,
                "the head is in the configuration already",
            ));
        }
        configuration.requests.push(HeadRequest { name, wanted });
        None
    });
    if let Some((error, message)) = error {
        resource.post_error(error, message);
    }
}

impl Dispatch<ZwlrOutputConfigurationHeadV1, ConfigurationHeadData> for State {
    fn request(
        _state: &mut Self,
        _client: &Client,
        resource: &ZwlrOutputConfigurationHeadV1,
        request: zwlr_output_configuration_head_v1::Request,
        data: &ConfigurationHeadData,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let result = data.configuration.with(|configuration| {
            let mut requests = configuration.requests.iter_mut();
            match requests.find(|r| r.name == data.head) {
                Some(HeadRequest {
                    wanted: Some(wanted),
                    ..
                }) => set_property(wanted, &data.head, request),
                _ => Ok(()),
            }
        });
        if let Err((error, message)) = result {
            resource.post_error(error, message);
        }
    }
}

type PropertyError = (zwlr_output_configuration_head_v1::Error, &'static str);

/// Writes down one property. Only what the protocol calls an error is one
/// here; what rustwm does not support makes the whole configuration fail.
fn set_property(
    wanted: &mut Wanted,
    head: &str,
    request: zwlr_output_configuration_head_v1::Request,
) -> Result<(), PropertyError> {
    use zwlr_output_configuration_head_v1::{Error, Request};

    match request {
        Request::SetMode { mode } => {
            let mode = mode
                .data::<ModeData>()
                .filter(|data| data.head == head)
                .ok_or((Error::InvalidMode, "the mode belongs to another head"))?
                .mode;
            set_once(&mut wanted.mode, ModeRequest::Listed(mode))
        }
        Request::SetCustomMode {
            width,
            height,
            refresh,
        } => {
            if width <= 0 || height <= 0 || refresh < 0 {
                return Err((Error::InvalidCustomMode, "the mode has no size"));
            }
            set_once(&mut wanted.mode, ModeRequest::Custom)
        }
        Request::SetPosition { x, y } => set_once(&mut wanted.position, (x, y)),
        Request::SetTransform { transform } => match transform {
            WEnum::Value(transform) => set_once(&mut wanted.transform, transform.into()),
            WEnum::Unknown(_) => Err((Error::InvalidTransform, "unknown transform")),
        },
        Request::SetScale { scale } => {
            if scale <= 0.0 {
                return Err((Error::InvalidScale, "the scale has to be positive"));
            }
            set_once(&mut wanted.scale, scale)
        }
        Request::SetAdaptiveSync { state } => match state {
            WEnum::Value(state) => set_once(
                &mut wanted.adaptive_sync,
                state == AdaptiveSyncState::Enabled,
            ),
            WEnum::Unknown(_) => Err((
                Error::InvalidAdaptiveSyncState,
                "unknown adaptive sync state",
            )),
        },
        _ => Ok(()),
    }
}

fn set_once<T>(property: &mut Option<T>, value: T) -> Result<(), PropertyError> {
    if property.is_some() {
        return Err((
            zwlr_output_configuration_head_v1::Error::AlreadySet,
            "the property was set already",
        ));
    }
    *property = Some(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use smithay::utils::Transform;

    use super::*;
    use crate::edid::Identity;

    fn head() -> Head {
        Head {
            name: "DP-1".into(),
            identity: Identity {
                make: "DEL".into(),
                model: "DELL U2720Q".into(),
                serial: Some("8YB0V83".into()),
            },
            size_mm: (597, 336),
            modes: Vec::new(),
            preferred: None,
            default_scale: 1.0,
            can_rotate: true,
            active: None,
        }
    }

    #[test]
    fn descriptions_end_with_the_connector() {
        assert_eq!(description(&head()), "DEL DELL U2720Q 8YB0V83 (DP-1)");
        let unknown = Head {
            identity: Identity::unknown(),
            ..head()
        };
        assert_eq!(description(&unknown), "Unknown Unknown (DP-1)");
    }

    #[test]
    fn the_serial_goes_up_only_when_an_output_changed() {
        let mut management = OutputManagementState::default();
        assert_eq!(management.update(vec![head()]), Some(vec![]));
        assert_eq!(management.serial, 1);
        assert_eq!(management.update(vec![head()]), None);
        assert_eq!(management.serial, 1);
        assert_eq!(management.update(vec![]), Some(vec![head()]));
        assert_eq!(management.serial, 2);
    }

    #[test]
    fn a_changed_setting_keeps_the_head_and_another_monitor_does_not() {
        let mode = Mode {
            size: (1920, 1080).into(),
            refresh: 60_000,
        };
        let turned_on = Head {
            active: Some(Active {
                mode,
                position: (0, 0),
                scale: 1.0,
                transform: Transform::Normal,
            }),
            ..head()
        };
        assert!(same_monitor(&head(), &turned_on));
        let swapped = Head {
            modes: vec![mode],
            ..head()
        };
        assert!(!same_monitor(&head(), &swapped));
    }

    #[test]
    fn properties_are_set_once() {
        use zwlr_output_configuration_head_v1::{Error, Request};

        let mut wanted = Wanted::default();
        let position = |x| Request::SetPosition { x, y: 0 };
        assert!(set_property(&mut wanted, "DP-1", position(1)).is_ok());
        let again = set_property(&mut wanted, "DP-1", position(2));
        assert_eq!(again.unwrap_err().0, Error::AlreadySet);
        assert_eq!(wanted.position, Some((1, 0)));

        let zero = Request::SetScale { scale: 0.0 };
        let error = set_property(&mut wanted, "DP-1", zero).unwrap_err().0;
        assert_eq!(error, Error::InvalidScale);
    }
}
