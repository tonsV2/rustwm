//! A test client for ext-workspace: prints the listed desktops, the current
//! one in brackets, and the number of outputs each time they change.
//!
//! `workspaces [--late-outputs] [--activate NUMBER [--no-commit]]`: with
//! `--activate` it switches to a listed desktop, prints the changes that
//! brings and exits; `--no-commit` leaves out the commit, so nothing should
//! happen. With `--late-outputs` it binds the outputs only once it has the
//! desktops.

use std::{env, error::Error};

use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle, delegate_noop, event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_output::WlOutput,
        wl_registry::{self, WlRegistry},
    },
};
use wayland_protocols::ext::workspace::v1::client::{
    ext_workspace_group_handle_v1::{self, ExtWorkspaceGroupHandleV1},
    ext_workspace_handle_v1::{self, ExtWorkspaceHandleV1, State},
    ext_workspace_manager_v1::{self, ExtWorkspaceManagerV1},
};

#[derive(Default)]
struct Client {
    workspaces: Vec<Workspace>,
    /// The outputs the group is on.
    outputs: Vec<WlOutput>,
    finished: bool,
}

struct Workspace {
    handle: ExtWorkspaceHandleV1,
    name: String,
    active: bool,
}

impl Client {
    fn workspace(&mut self, handle: &ExtWorkspaceHandleV1) -> Option<&mut Workspace> {
        self.workspaces.iter_mut().find(|w| &w.handle == handle)
    }

    fn print(&self) {
        let mut names: Vec<String> = self
            .workspaces
            .iter()
            .map(|w| match w.active {
                true => format!("[{}]", w.name),
                false => format!(" {} ", w.name),
            })
            .collect();
        names.sort_by(|a, b| a[1..].cmp(&b[1..]));
        println!("{}  outputs: {}", names.join(""), self.outputs.len());
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut activate = None;
    let mut commit = true;
    let mut late_outputs = false;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--activate" => activate = Some(args.next().ok_or("--activate needs a number")?),
            "--no-commit" => commit = false,
            "--late-outputs" => late_outputs = true,
            _ => return Err(format!("unknown argument {arg}").into()),
        }
    }

    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Client>(&connection)?;
    let qh = queue.handle();
    let bind_outputs = || {
        for global in globals.contents().clone_list() {
            if global.interface == WlOutput::interface().name {
                bind_output(globals.registry(), global.name, &qh);
            }
        }
    };

    let mut client = Client::default();
    if !late_outputs {
        bind_outputs();
    }
    let manager: ExtWorkspaceManagerV1 = globals.bind(&qh, 1..=1, ())?;
    queue.roundtrip(&mut client)?;
    if late_outputs {
        bind_outputs();
    }

    let Some(name) = activate else {
        loop {
            queue.blocking_dispatch(&mut client)?;
        }
    };
    let workspace = client.workspaces.iter().find(|w| w.name == name);
    let workspace = workspace.ok_or_else(|| format!("desktop {name} is not listed"))?;
    workspace.handle.activate();
    if commit {
        manager.commit();
    }
    // The switch happens after the first reply is sent, and its events come
    // before the second, unless another client switched less than 50 ms ago:
    // then it happens a little later, after this client has gone.
    queue.roundtrip(&mut client)?;
    queue.roundtrip(&mut client)?;
    manager.stop();
    while !client.finished {
        queue.blocking_dispatch(&mut client)?;
    }
    Ok(())
}

fn bind_output(registry: &WlRegistry, name: u32, qh: &QueueHandle<Client>) {
    registry.bind::<WlOutput, _, _>(name, 1, qh, ());
}

impl Dispatch<ExtWorkspaceManagerV1, ()> for Client {
    fn event(
        client: &mut Self,
        _: &ExtWorkspaceManagerV1,
        event: ext_workspace_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_workspace_manager_v1::Event::Workspace { workspace } => {
                client.workspaces.push(Workspace {
                    handle: workspace,
                    name: String::new(),
                    active: false,
                });
            }
            ext_workspace_manager_v1::Event::Done => client.print(),
            ext_workspace_manager_v1::Event::Finished => client.finished = true,
            _ => {}
        }
    }

    event_created_child!(Client, ExtWorkspaceManagerV1, [
        ext_workspace_manager_v1::EVT_WORKSPACE_GROUP_OPCODE => (ExtWorkspaceGroupHandleV1, ()),
        ext_workspace_manager_v1::EVT_WORKSPACE_OPCODE => (ExtWorkspaceHandleV1, ()),
    ]);
}

impl Dispatch<ExtWorkspaceGroupHandleV1, ()> for Client {
    fn event(
        client: &mut Self,
        _: &ExtWorkspaceGroupHandleV1,
        event: ext_workspace_group_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_workspace_group_handle_v1::Event::OutputEnter { output } => {
                client.outputs.push(output);
            }
            ext_workspace_group_handle_v1::Event::OutputLeave { output } => {
                client.outputs.retain(|o| o != &output);
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtWorkspaceHandleV1, ()> for Client {
    fn event(
        client: &mut Self,
        handle: &ExtWorkspaceHandleV1,
        event: ext_workspace_handle_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let ext_workspace_handle_v1::Event::Removed = event {
            client.workspaces.retain(|w| &w.handle != handle);
            handle.destroy();
            return;
        }
        let Some(workspace) = client.workspace(handle) else {
            return;
        };
        match event {
            ext_workspace_handle_v1::Event::Name { name } => workspace.name = name,
            ext_workspace_handle_v1::Event::State { state } => {
                workspace.active = state.into_result().is_ok_and(|s| s.contains(State::Active));
            }
            _ => {}
        }
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Client {
    fn event(
        _: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        // A monitor plugged in later.
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == WlOutput::interface().name
        {
            bind_output(registry, name, qh);
        }
    }
}

delegate_noop!(Client: ignore WlOutput);
