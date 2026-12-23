//! virtual-keyboard: lets tools such as `wtype` type into the focused
//! window.
//!
//! Smithay sends the keys straight to the focused client with the virtual
//! keyboard's own keymap, past rustwm's key bindings, and gives the client
//! the real keymap back on the next real key. rustwm handles the requests
//! first, for what Smithay leaves out: nothing is typed into the lock
//! screen, typing counts as user activity, and keys and modifiers still held
//! when a virtual keyboard goes away are released. The keymap is copied
//! into rustwm's own memory file before Smithay maps it, see [`copy_keymap`].

use std::{
    fs::File,
    io::{self, Write},
    os::{fd::OwnedFd, unix::fs::FileExt},
};

use smithay::{
    backend::input::KeyState,
    reexports::{
        rustix::fs::{MemfdFlags, memfd_create},
        wayland_protocols_misc::zwp_virtual_keyboard_v1::server::{
            zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
            zwp_virtual_keyboard_v1::{self, ZwpVirtualKeyboardV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, Resource, backend::ClientId,
            delegate_dispatch, delegate_global_dispatch, protocol::wl_keyboard,
        },
    },
    utils::SERIAL_COUNTER,
    wayland::virtual_keyboard::{
        VirtualKeyboardManagerGlobalData, VirtualKeyboardManagerState, VirtualKeyboardUserData,
    },
};

use crate::state::State;

/// The largest keymap accepted. Real ones are well under 100 KiB.
const MAX_KEYMAP_SIZE: u32 = 1 << 20;

/// A copy of the client's keymap in a memory file of rustwm's own.
/// libxkbcommon maps the file it is given for the size the client claims,
/// and reading past the end of a shorter file, or of one the client shrinks
/// while it is mapped, kills rustwm with SIGBUS. `pread` instead fails
/// cleanly on a short file.
fn copy_keymap(fd: OwnedFd, size: u32) -> io::Result<OwnedFd> {
    if size == 0 || size > MAX_KEYMAP_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("keymap size {size} is outside 1..={MAX_KEYMAP_SIZE}"),
        ));
    }
    let file = File::from(fd);
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "keymap is not a regular file",
        ));
    }
    let mut keymap = vec![0; size as usize];
    file.read_exact_at(&mut keymap, 0)?;
    let mut copy = File::from(memfd_create("rustwm-keymap", MemfdFlags::CLOEXEC)?);
    copy.write_all(&keymap)?;
    Ok(copy.into())
}

/// The virtual keyboards in use.
#[derive(Debug)]
pub struct VirtualKeyboards {
    _manager: VirtualKeyboardManagerState,
    keyboards: Vec<VirtualKeyboard>,
}

#[derive(Debug)]
struct VirtualKeyboard {
    resource: ZwpVirtualKeyboardV1,
    /// Keys the focused client saw pressed, as evdev codes.
    pressed: Vec<u32>,
    /// Whether it last set any modifier.
    modified: bool,
    /// Smithay may hold modifiers this keyboard did not set: it keeps one
    /// set for all virtual keyboards, even after the one that set them is
    /// gone, and misses changes made while the screen is locked.
    stale_modifiers: bool,
}

impl VirtualKeyboards {
    /// Hidden from sandboxed clients.
    pub fn new(dh: &DisplayHandle) -> Self {
        Self {
            _manager: VirtualKeyboardManagerState::new::<State, _>(
                dh,
                crate::security::is_privileged,
            ),
            keyboards: Vec::new(),
        }
    }

    /// The entry for `resource`, made on its first request, since Smithay
    /// creates the object.
    fn entry(&mut self, resource: &ZwpVirtualKeyboardV1) -> &mut VirtualKeyboard {
        let known = self.keyboards.iter().position(|k| &k.resource == resource);
        let index = known.unwrap_or_else(|| {
            self.keyboards.push(VirtualKeyboard {
                resource: resource.clone(),
                pressed: Vec::new(),
                modified: false,
                stale_modifiers: true,
            });
            self.keyboards.len() - 1
        });
        &mut self.keyboards[index]
    }
}

impl VirtualKeyboard {
    /// Records a key; false for a release without a press, which is dropped.
    fn track_key(&mut self, key: u32, state: KeyState) -> bool {
        let held = self.pressed.contains(&key);
        match state {
            KeyState::Pressed if !held => self.pressed.push(key),
            KeyState::Pressed => {}
            KeyState::Released => self.pressed.retain(|&k| k != key),
        }
        held || state == KeyState::Pressed
    }
}

impl State {
    /// Whether to pass `request` on to Smithay.
    fn accept_virtual_key_request(
        &mut self,
        resource: &ZwpVirtualKeyboardV1,
        request: &zwp_virtual_keyboard_v1::Request,
    ) -> bool {
        let locked = self.is_locked();
        match *request {
            zwp_virtual_keyboard_v1::Request::Key { key, state, .. } => {
                let state = if state == 1 {
                    KeyState::Pressed
                } else {
                    KeyState::Released
                };
                if locked {
                    if state == KeyState::Released {
                        self.virtual_keyboards.entry(resource).track_key(key, state);
                    }
                    return false;
                }
                // The window gets no input while the screenshot overlay is
                // open, only the releases of keys it has.
                let kept_back = state == KeyState::Pressed && self.screenshot_overlay_open();
                self.virtual_key_activity(state)
                    && !kept_back
                    && self.virtual_keyboards.entry(resource).track_key(key, state)
            }
            zwp_virtual_keyboard_v1::Request::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
            } => {
                let keyboard = self.virtual_keyboards.entry(resource);
                if locked {
                    keyboard.stale_modifiers = true;
                    return false;
                }
                keyboard.modified = [mods_depressed, mods_latched, mods_locked, group] != [0; 4];
                true
            }
            _ => true,
        }
    }

    /// Releases what a virtual keyboard still held when it went away, as
    /// after `wtype -M ctrl v`. Otherwise the client would go on repeating
    /// the key, or take the next click as a Ctrl+click.
    fn release_virtual_keyboard(&mut self, keyboard: VirtualKeyboard) {
        // Locking took the focus from the window that had the keys.
        if self.is_locked() || (keyboard.pressed.is_empty() && !keyboard.modified) {
            return;
        }
        let Some(real) = self.seat.get_keyboard() else {
            return;
        };
        let Some(client) = real.current_focus().and_then(|surface| surface.client()) else {
            return;
        };
        let serial = SERIAL_COUNTER.next_serial().into();
        let time = self.input_time();
        let mods = real.modifier_state().serialized;
        for wl_keyboard in real.client_keyboards(&client) {
            for &key in &keyboard.pressed {
                wl_keyboard.key(serial, time, key, wl_keyboard::KeyState::Released);
            }
            wl_keyboard.modifiers(
                serial,
                mods.depressed,
                mods.latched,
                mods.locked,
                mods.layout_effective,
            );
        }
    }
}

// The keyboard object is dispatched here rather than by the delegate macro.
delegate_global_dispatch!(State: [ZwpVirtualKeyboardManagerV1: VirtualKeyboardManagerGlobalData] => VirtualKeyboardManagerState);
delegate_dispatch!(State: [ZwpVirtualKeyboardManagerV1: ()] => VirtualKeyboardManagerState);

type KeyboardData = VirtualKeyboardUserData<State>;

impl Dispatch<ZwpVirtualKeyboardV1, KeyboardData> for State {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ZwpVirtualKeyboardV1,
        request: zwp_virtual_keyboard_v1::Request,
        data: &KeyboardData,
        dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if !state.accept_virtual_key_request(resource, &request) {
            return;
        }
        let request = match request {
            zwp_virtual_keyboard_v1::Request::Keymap { format, fd, size } => {
                match copy_keymap(fd, size) {
                    Ok(fd) => zwp_virtual_keyboard_v1::Request::Keymap { format, fd, size },
                    Err(err) => {
                        tracing::warn!("ignoring a virtual keyboard's keymap: {err}");
                        return;
                    }
                }
            }
            request => request,
        };
        let uses_modifiers = matches!(
            request,
            zwp_virtual_keyboard_v1::Request::Key { .. }
                | zwp_virtual_keyboard_v1::Request::Modifiers { .. }
        );
        if uses_modifiers
            && std::mem::take(&mut state.virtual_keyboards.entry(resource).stale_modifiers)
        {
            let clear = zwp_virtual_keyboard_v1::Request::Modifiers {
                mods_depressed: 0,
                mods_latched: 0,
                mods_locked: 0,
                group: 0,
            };
            <VirtualKeyboardManagerState as Dispatch<_, KeyboardData, Self>>::request(
                state, client, resource, clear, data, dh, data_init,
            );
        }
        <VirtualKeyboardManagerState as Dispatch<_, KeyboardData, Self>>::request(
            state, client, resource, request, data, dh, data_init,
        );
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        resource: &ZwpVirtualKeyboardV1,
        _data: &KeyboardData,
    ) {
        let keyboards = &mut state.virtual_keyboards.keyboards;
        if let Some(index) = keyboards.iter().position(|k| &k.resource == resource) {
            let keyboard = keyboards.swap_remove(index);
            state.release_virtual_keyboard(keyboard);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file_with(contents: &[u8]) -> File {
        let mut file = File::from(memfd_create("test-keymap", MemfdFlags::CLOEXEC).unwrap());
        file.write_all(contents).unwrap();
        file
    }

    fn read_all(fd: OwnedFd) -> Vec<u8> {
        let file = File::from(fd);
        let mut contents = vec![0; file.metadata().unwrap().len() as usize];
        file.read_exact_at(&mut contents, 0).unwrap();
        contents
    }

    #[test]
    fn a_keymap_claimed_larger_than_its_file_is_rejected() {
        let file = file_with(b"xkb_keymap {");
        assert!(copy_keymap(file.into(), 64 << 20).is_err());
        let file = file_with(b"xkb_keymap {");
        assert!(copy_keymap(file.into(), 13).is_err());
    }

    #[test]
    fn empty_and_oversized_keymaps_are_rejected() {
        let file = file_with(b"xkb_keymap {");
        assert!(copy_keymap(file.into(), 0).is_err());
        let file = file_with(&vec![b' '; MAX_KEYMAP_SIZE as usize + 1]);
        assert!(copy_keymap(file.into(), MAX_KEYMAP_SIZE + 1).is_err());
    }

    #[test]
    fn a_pipe_is_rejected() {
        let (reader, _writer) = smithay::reexports::rustix::pipe::pipe().unwrap();
        assert!(copy_keymap(reader, 12).is_err());
    }

    #[test]
    fn the_copy_has_the_claimed_size_and_outlives_changes_to_the_original() {
        let file = file_with(b"xkb_keymap {};\0trailing");
        let original = file.try_clone().unwrap();
        let copy = copy_keymap(file.into(), 15).unwrap();
        original.set_len(0).unwrap();
        assert_eq!(read_all(copy), b"xkb_keymap {};\0");
    }
}
