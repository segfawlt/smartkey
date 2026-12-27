//! In-process `16x16` `wl_shm` + `xdg_toplevel` + `zwp_text_input_v3` probe client, plus JSONL
//! Unix-socket listener and client for optional external GTK4 / Qt6 / `smartkey-gui` probes.
#![cfg(target_os = "linux")]

use crate::traits::{
    validate_unix_socket_path, ContentPurpose, ProbeCommand, ProbeOracle, ProbeSnapshot,
};
use std::ffi::{c_char, c_int, c_void};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_keyboard, wl_registry, wl_seat, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ZwpTextInputV3},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};

const SHM_WIDTH: i32 = 16;
const SHM_HEIGHT: i32 = 16;
const SHM_STRIDE: i32 = SHM_WIDTH * 4;
const SHM_BYTES: usize = (SHM_STRIDE * SHM_HEIGHT) as usize;

fn purpose_to_wp(p: ContentPurpose) -> zwp_text_input_v3::ContentPurpose {
    match p {
        ContentPurpose::Normal => zwp_text_input_v3::ContentPurpose::Normal,
        ContentPurpose::Password => zwp_text_input_v3::ContentPurpose::Password,
        ContentPurpose::Terminal => zwp_text_input_v3::ContentPurpose::Terminal,
    }
}

fn create_shm_buffer_fd(byte_len: usize) -> Result<OwnedFd, String> {
    let raw_fd = unsafe { libc::memfd_create(c"smartkey-e2e-shm".as_ptr(), libc::MFD_CLOEXEC) };
    if raw_fd < 0 {
        return Err(format!(
            "memfd_create shm failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let file = std::fs::File::from(fd);
    file.set_len(byte_len as u64)
        .map_err(|e| format!("failed to size shm memfd: {e}"))?;
    Ok(file.into())
}

const XKB_CONTEXT_NO_FLAGS: u32 = 0;
const XKB_KEYMAP_FORMAT_TEXT_V1: u32 = 1;
const XKB_KEYMAP_COMPILE_NO_FLAGS: u32 = 0;
const XKB_MAX_KEYMAP_SIZE: u32 = 16 * 1024 * 1024;
const XKB_KEY_BACKSPACE: u32 = 0xff08;
const XKB_KEY_LEFT: u32 = 0xff51;
const XKB_KEY_DELETE: u32 = 0xffff;

struct XkbApi {
    _lib: *mut c_void,
    context_new: unsafe extern "C" fn(u32) -> *mut c_void,
    context_unref: unsafe extern "C" fn(*mut c_void),
    keymap_new_from_buffer:
        unsafe extern "C" fn(*mut c_void, *const c_char, usize, u32, u32) -> *mut c_void,
    keymap_unref: unsafe extern "C" fn(*mut c_void),
    state_new: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    state_unref: unsafe extern "C" fn(*mut c_void),
    state_update_mask: unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32, u32, u32) -> u32,
    state_key_get_one_sym: unsafe extern "C" fn(*mut c_void, u32) -> u32,
    state_key_get_utf8: unsafe extern "C" fn(*mut c_void, u32, *mut c_char, usize) -> c_int,
}

unsafe impl Send for XkbApi {}
unsafe impl Sync for XkbApi {}

fn load_xkb_api() -> Option<&'static XkbApi> {
    static API: OnceLock<Option<XkbApi>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let mut handle = libc::dlopen(
            c"libxkbcommon.so.0".as_ptr(),
            libc::RTLD_NOW | libc::RTLD_LOCAL,
        );
        if handle.is_null() {
            handle = libc::dlopen(
                c"libxkbcommon.so".as_ptr(),
                libc::RTLD_NOW | libc::RTLD_LOCAL,
            );
        }
        if handle.is_null() {
            return None;
        }
        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                let ptr = libc::dlsym(handle, $name.as_ptr());
                if ptr.is_null() {
                    libc::dlclose(handle);
                    return None;
                }
                std::mem::transmute::<*mut c_void, $ty>(ptr)
            }};
        }
        Some(XkbApi {
            _lib: handle,
            context_new: sym!(c"xkb_context_new", unsafe extern "C" fn(u32) -> *mut c_void),
            context_unref: sym!(c"xkb_context_unref", unsafe extern "C" fn(*mut c_void)),
            keymap_new_from_buffer: sym!(
                c"xkb_keymap_new_from_buffer",
                unsafe extern "C" fn(*mut c_void, *const c_char, usize, u32, u32) -> *mut c_void
            ),
            keymap_unref: sym!(c"xkb_keymap_unref", unsafe extern "C" fn(*mut c_void)),
            state_new: sym!(c"xkb_state_new", unsafe extern "C" fn(*mut c_void) -> *mut c_void),
            state_unref: sym!(c"xkb_state_unref", unsafe extern "C" fn(*mut c_void)),
            state_update_mask: sym!(
                c"xkb_state_update_mask",
                unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32, u32, u32) -> u32
            ),
            state_key_get_one_sym: sym!(
                c"xkb_state_key_get_one_sym",
                unsafe extern "C" fn(*mut c_void, u32) -> u32
            ),
            state_key_get_utf8: sym!(
                c"xkb_state_key_get_utf8",
                unsafe extern "C" fn(*mut c_void, u32, *mut c_char, usize) -> c_int
            ),
        })
    })
    .as_ref()
}

struct XkbKeymapDecoder {
    api: Option<&'static XkbApi>,
    context: *mut c_void,
    keymap: *mut c_void,
    state: *mut c_void,
    mods_depressed: u32,
    mods_latched: u32,
    mods_locked: u32,
    group: u32,
}

impl Default for XkbKeymapDecoder {
    fn default() -> Self {
        Self {
            api: None,
            context: std::ptr::null_mut(),
            keymap: std::ptr::null_mut(),
            state: std::ptr::null_mut(),
            mods_depressed: 0,
            mods_latched: 0,
            mods_locked: 0,
            group: 0,
        }
    }
}

impl Drop for XkbKeymapDecoder {
    fn drop(&mut self) {
        if let Some(api) = self.api {
            unsafe {
                if !self.state.is_null() {
                    (api.state_unref)(self.state);
                    self.state = std::ptr::null_mut();
                }
                if !self.keymap.is_null() {
                    (api.keymap_unref)(self.keymap);
                    self.keymap = std::ptr::null_mut();
                }
                if !self.context.is_null() {
                    (api.context_unref)(self.context);
                    self.context = std::ptr::null_mut();
                }
            }
        }
    }
}

impl XkbKeymapDecoder {
    fn ensure_context(&mut self) -> Option<(&'static XkbApi, *mut c_void)> {
        if self.api.is_none() {
            self.api = load_xkb_api();
        }
        let api = self.api?;
        if self.context.is_null() {
            let ctx = unsafe { (api.context_new)(XKB_CONTEXT_NO_FLAGS) };
            if ctx.is_null() {
                return None;
            }
            self.context = ctx;
        }
        Some((api, self.context))
    }

    fn load_keymap_fd(&mut self, fd: RawFd, size: u32) -> bool {
        if size == 0 || size > XKB_MAX_KEYMAP_SIZE {
            return false;
        }
        let Some((api, ctx)) = self.ensure_context() else {
            return false;
        };
        let map_len = size as usize;
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                map_len,
                libc::PROT_READ,
                libc::MAP_PRIVATE,
                fd,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return false;
        }

        let new_keymap = unsafe {
            let bytes = std::slice::from_raw_parts(ptr as *const u8, map_len);
            let mut len = bytes.len();
            while len > 0 && bytes[len - 1] == 0 {
                len -= 1;
            }
            let km = if len == 0 {
                std::ptr::null_mut()
            } else {
                (api.keymap_new_from_buffer)(
                    ctx,
                    bytes.as_ptr() as *const c_char,
                    len,
                    XKB_KEYMAP_FORMAT_TEXT_V1,
                    XKB_KEYMAP_COMPILE_NO_FLAGS,
                )
            };
            libc::munmap(ptr, map_len);
            km
        };

        if new_keymap.is_null() {
            return false;
        }
        let new_state = unsafe { (api.state_new)(new_keymap) };
        if new_state.is_null() {
            unsafe { (api.keymap_unref)(new_keymap) };
            return false;
        }

        unsafe {
            if !self.state.is_null() {
                (api.state_unref)(self.state);
            }
            if !self.keymap.is_null() {
                (api.keymap_unref)(self.keymap);
            }
            self.keymap = new_keymap;
            self.state = new_state;
            (api.state_update_mask)(
                self.state,
                self.mods_depressed,
                self.mods_latched,
                self.mods_locked,
                0,
                0,
                self.group,
            );
        }
        true
    }

    fn update_modifiers(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        self.mods_depressed = depressed;
        self.mods_latched = latched;
        self.mods_locked = locked;
        self.group = group;
        if let Some(api) = self.api {
            if !self.state.is_null() {
                unsafe {
                    (api.state_update_mask)(
                        self.state,
                        depressed,
                        latched,
                        locked,
                        0,
                        0,
                        group,
                    );
                }
            }
        }
    }

    fn has_keymap(&self) -> bool {
        self.api.is_some() && !self.state.is_null()
    }

    fn key_sym(&self, evdev_key: u32) -> Option<u32> {
        let api = self.api?;
        if self.state.is_null() {
            return None;
        }
        let xkb_key = evdev_key.checked_add(8)?;
        let sym = unsafe { (api.state_key_get_one_sym)(self.state, xkb_key) };
        if sym == 0 {
            None
        } else {
            Some(sym)
        }
    }

    fn key_utf8(&self, evdev_key: u32) -> Option<String> {
        let api = self.api?;
        if self.state.is_null() {
            return None;
        }
        let xkb_key = evdev_key.checked_add(8)?;
        let mut stack_buf = [0u8; 64];
        let needed = unsafe {
            (api.state_key_get_utf8)(
                self.state,
                xkb_key,
                stack_buf.as_mut_ptr() as *mut c_char,
                stack_buf.len(),
            )
        };
        if needed <= 0 {
            return None;
        }
        let needed_usize = needed as usize;
        if needed_usize < stack_buf.len() {
            return std::str::from_utf8(&stack_buf[..needed_usize])
                .ok()
                .map(str::to_string);
        }
        let mut heap_buf = vec![0u8; needed_usize + 1];
        let written = unsafe {
            (api.state_key_get_utf8)(
                self.state,
                xkb_key,
                heap_buf.as_mut_ptr() as *mut c_char,
                heap_buf.len(),
            )
        };
        if written <= 0 {
            return None;
        }
        let len = (written as usize).min(heap_buf.len());
        std::str::from_utf8(&heap_buf[..len])
            .ok()
            .map(str::to_string)
    }
}

#[derive(Default)]
struct ProbeState {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    wm_base: Option<XdgWmBase>,
    seat: Option<wl_seat::WlSeat>,
    ti_manager: Option<ZwpTextInputManagerV3>,
    surface: Option<wl_surface::WlSurface>,
    buffer: Option<wl_buffer::WlBuffer>,
    configured: bool,
    closed: bool,

    ti: Option<ZwpTextInputV3>,
    commit_serial: u32,
    last_done_serial: u32,
    last_resynced_done_serial: Option<u32>,
    pending_delete_before: u32,
    pending_delete_after: u32,
    pending_commit_str: Option<String>,
    focused: bool,
    suppress_ti_events: bool,

    text: String,
    cursor_chars: usize,
    anchor_chars: usize,
    purpose: ContentPurpose,
    surrounding_enabled: bool,
    drop_delete_surrounding: bool,

    shift_depressed: bool,
    ctrl_depressed: bool,
    last_ctrl_s_seen: bool,
    xkb: XkbKeymapDecoder,
}

impl ProbeState {
    fn byte_offset_for_char(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }

    fn apply_commit_text(&mut self, committed: &str) {
        let byte_pos = self.byte_offset_for_char(self.cursor_chars);
        self.text.insert_str(byte_pos, committed);
        self.cursor_chars += committed.chars().count();
        self.anchor_chars = self.cursor_chars;
    }

    fn apply_backspace_one(&mut self) {
        if self.cursor_chars > 0 {
            let start = self.byte_offset_for_char(self.cursor_chars - 1);
            let end = self.byte_offset_for_char(self.cursor_chars);
            self.text.replace_range(start..end, "");
            self.cursor_chars -= 1;
            self.anchor_chars = self.cursor_chars;
        }
    }

    fn apply_delete_forward_one(&mut self) {
        let char_len = self.text.chars().count();
        if self.cursor_chars < char_len {
            let start = self.byte_offset_for_char(self.cursor_chars);
            let end = self.byte_offset_for_char(self.cursor_chars + 1);
            self.text.replace_range(start..end, "");
            self.anchor_chars = self.cursor_chars;
        }
    }

    fn apply_delete_surrounding(&mut self, before_bytes: u32, after_bytes: u32) {
        if self.drop_delete_surrounding {
            return;
        }
        let cursor_byte = self.byte_offset_for_char(self.cursor_chars);
        let start = cursor_byte.saturating_sub(before_bytes as usize);
        let end = (cursor_byte + after_bytes as usize).min(self.text.len());
        let mut safe_start = start;
        while safe_start > 0 && !self.text.is_char_boundary(safe_start) {
            safe_start -= 1;
        }
        let mut safe_end = end;
        while safe_end < self.text.len() && !self.text.is_char_boundary(safe_end) {
            safe_end += 1;
        }
        let deleted_chars = self.text[safe_start..cursor_byte].chars().count();
        self.text.replace_range(safe_start..safe_end, "");
        self.cursor_chars = self.cursor_chars.saturating_sub(deleted_chars);
        self.anchor_chars = self.cursor_chars;
    }

    fn send_ti_state(&mut self) {
        let Some(ref ti) = self.ti else {
            return;
        };
        if !self.focused {
            return;
        }
        ti.enable();
        ti.set_content_type(
            zwp_text_input_v3::ContentHint::None,
            purpose_to_wp(self.purpose),
        );
        if self.surrounding_enabled {
            let cursor_bytes = self.byte_offset_for_char(self.cursor_chars) as i32;
            let anchor_bytes = self.byte_offset_for_char(self.anchor_chars) as i32;
            ti.set_surrounding_text(self.text.clone(), cursor_bytes, anchor_bytes);
        }
        ti.set_cursor_rectangle(0, 0, 1, 16);
        self.commit_serial = self.commit_serial.wrapping_add(1);
        ti.commit();
    }

    fn snapshot(&self) -> ProbeSnapshot {
        ProbeSnapshot {
            text: self.text.clone(),
            cursor_chars: self.cursor_chars,
            anchor_chars: self.anchor_chars,
            focused: self.focused,
            purpose: self.purpose,
            drop_delete_surrounding: self.drop_delete_surrounding,
            surrounding_enabled: self.surrounding_enabled,
            last_ctrl_s_seen: self.last_ctrl_s_seen,
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for ProbeState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "wl_shm" if state.shm.is_none() => {
                    state.shm = Some(registry.bind(name, version.min(1), qh, ()));
                }
                "xdg_wm_base" if state.wm_base.is_none() => {
                    state.wm_base = Some(registry.bind(name, version.min(5), qh, ()));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(7), qh, ()));
                }
                "zwp_text_input_manager_v3" if state.ti_manager.is_none() => {
                    state.ti_manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for ProbeState {
    fn event(
        _: &mut Self,
        _: &wl_compositor::WlCompositor,
        _: wl_compositor::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<wl_shm::WlShm, ()> for ProbeState {
    fn event(
        _: &mut Self,
        _: &wl_shm::WlShm,
        _: wl_shm::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<wl_shm_pool::WlShmPool, ()> for ProbeState {
    fn event(
        _: &mut Self,
        _: &wl_shm_pool::WlShmPool,
        _: wl_shm_pool::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<wl_buffer::WlBuffer, ()> for ProbeState {
    fn event(
        _: &mut Self,
        _: &wl_buffer::WlBuffer,
        _: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<wl_surface::WlSurface, ()> for ProbeState {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        _: wl_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<wl_seat::WlSeat, ()> for ProbeState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
impl Dispatch<ZwpTextInputManagerV3, ()> for ProbeState {
    fn event(
        _: &mut Self,
        _: &ZwpTextInputManagerV3,
        _: wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgWmBase, ()> for ProbeState {
    fn event(
        _: &mut Self,
        wm: &XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for ProbeState {
    fn event(
        state: &mut Self,
        xdg_surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            xdg_surface.ack_configure(serial);
            state.configured = true;
            if let (Some(ref surf), Some(ref buf)) = (&state.surface, &state.buffer) {
                surf.attach(Some(buf), 0, 0);
                surf.damage_buffer(0, 0, SHM_WIDTH, SHM_HEIGHT);
                surf.commit();
            }
        }
    }
}

impl Dispatch<XdgToplevel, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Close = event {
            state.closed = true;
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                state.xkb.load_keymap_fd(fd.as_raw_fd(), size);
            }
            wl_keyboard::Event::Modifiers {
                mods_depressed,
                mods_latched,
                mods_locked,
                group,
                ..
            } => {
                state.shift_depressed = (mods_depressed & 1) != 0;
                state.ctrl_depressed = (mods_depressed & 4) != 0;
                state
                    .xkb
                    .update_modifiers(mods_depressed, mods_latched, mods_locked, group);
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(wl_keyboard::KeyState::Pressed),
                ..
            } => {
                if key == 31 && state.ctrl_depressed {
                    state.last_ctrl_s_seen = true;
                    return;
                }
                if !state.ctrl_depressed {
                    let sym = state.xkb.key_sym(key);
                    if key == 14 || sym == Some(XKB_KEY_BACKSPACE) {
                        state.apply_backspace_one();
                        state.send_ti_state();
                        return;
                    }
                    if key == 111 || sym == Some(XKB_KEY_DELETE) {
                        state.apply_delete_forward_one();
                        state.send_ti_state();
                        return;
                    }
                    if key == 105 || sym == Some(XKB_KEY_LEFT) {
                        state.cursor_chars = state.cursor_chars.saturating_sub(1);
                        state.anchor_chars = state.cursor_chars;
                        state.send_ti_state();
                        return;
                    }
                    if state.xkb.has_keymap() {
                        if let Some(txt) = state.xkb.key_utf8(key) {
                            if !txt.is_empty() && txt.chars().all(|c| c >= ' ' && c != '\x7f') {
                                state.apply_commit_text(&txt);
                                state.send_ti_state();
                            }
                        }
                    } else if let Some(ch) =
                        crate::wayland_vk::evdev_to_ascii(key, state.shift_depressed)
                    {
                        let mut buf = [0u8; 4];
                        state.apply_commit_text(ch.encode_utf8(&mut buf));
                        state.send_ti_state();
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwpTextInputV3, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _: &ZwpTextInputV3,
        event: zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_text_input_v3::Event::Enter { .. } => {
                state.focused = true;
                state.send_ti_state();
            }
            zwp_text_input_v3::Event::Leave { .. } => {
                state.focused = false;
            }
            zwp_text_input_v3::Event::DeleteSurroundingText {
                before_length,
                after_length,
            } => {
                if state.suppress_ti_events {
                    return;
                }
                state.pending_delete_before = before_length;
                state.pending_delete_after = after_length;
            }
            zwp_text_input_v3::Event::CommitString { text } => {
                if state.suppress_ti_events {
                    return;
                }
                state.pending_commit_str = text;
            }
            zwp_text_input_v3::Event::Done { serial } => {
                if state.suppress_ti_events {
                    return;
                }
                state.last_done_serial = serial;
                let del_b = std::mem::take(&mut state.pending_delete_before);
                let del_a = std::mem::take(&mut state.pending_delete_after);
                let commit = state.pending_commit_str.take();

                let mut del_applied = false;
                if (del_b > 0 || del_a > 0)
                    && (serial == state.commit_serial
                        || !state.surrounding_enabled
                        || state.commit_serial.wrapping_sub(serial) <= 4)
                {
                    state.apply_delete_surrounding(del_b, del_a);
                    del_applied = true;
                }

                let mut commit_applied = false;
                if let Some(txt) = commit {
                    state.apply_commit_text(&txt);
                    commit_applied = true;
                }

                if del_applied || commit_applied {
                    state.last_resynced_done_serial = None;
                    state.send_ti_state();
                } else if serial != state.commit_serial
                    && state.last_resynced_done_serial != Some(serial)
                {
                    state.last_resynced_done_serial = Some(serial);
                    state.send_ti_state();
                }
            }
            _ => {}
        }
    }
}

/// Persistent in-process Wayland `zwp_text_input_v3` client mapped via `16x16` `wl_shm` + `xdg_toplevel`.
pub struct TextInputV3Probe {
    conn: Connection,
    event_queue: EventQueue<ProbeState>,
    state: ProbeState,
    _pool: wl_shm_pool::WlShmPool,
    _xdg_surface: XdgSurface,
    _toplevel: XdgToplevel,
    _keyboard: wl_keyboard::WlKeyboard,
}

impl TextInputV3Probe {
    pub fn connect(socket_path: &Path, app_id: &str) -> Result<Self, String> {
        let stream = UnixStream::connect(socket_path).map_err(|e| {
            format!(
                "failed to connect probe to {}: {e}",
                socket_path.display()
            )
        })?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let conn = Connection::from_socket(stream)
            .map_err(|e| format!("probe Connection::from_socket failed: {e}"))?;
        let mut event_queue = conn.new_event_queue();
        let qh = event_queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut state = ProbeState {
            purpose: ContentPurpose::Normal,
            surrounding_enabled: true,
            ..ProbeState::default()
        };

        event_queue
            .roundtrip(&mut state)
            .map_err(|e| format!("probe registry roundtrip failed: {e}"))?;

        let compositor = state
            .compositor
            .clone()
            .ok_or_else(|| "compositor missing wl_compositor".to_string())?;
        let shm = state
            .shm
            .clone()
            .ok_or_else(|| "compositor missing wl_shm".to_string())?;
        let wm_base = state
            .wm_base
            .clone()
            .ok_or_else(|| "compositor missing xdg_wm_base".to_string())?;
        let seat = state
            .seat
            .clone()
            .ok_or_else(|| "compositor missing wl_seat".to_string())?;
        let ti_manager = state
            .ti_manager
            .clone()
            .ok_or_else(|| "compositor missing zwp_text_input_manager_v3".to_string())?;

        let shm_fd = create_shm_buffer_fd(SHM_BYTES)?;
        let pool = shm.create_pool(shm_fd.as_fd(), SHM_BYTES as i32, &qh, ());
        let buffer = pool.create_buffer(
            0,
            SHM_WIDTH,
            SHM_HEIGHT,
            SHM_STRIDE,
            wl_shm::Format::Argb8888,
            &qh,
            (),
        );
        let surface = compositor.create_surface(&qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surface.get_toplevel(&qh, ());
        toplevel.set_app_id(app_id.to_string());
        toplevel.set_title("SmartKey E2E Probe".to_string());
        surface.commit();

        let keyboard = seat.get_keyboard(&qh, ());
        let ti = ti_manager.get_text_input(&seat, &qh, ());
        state.surface = Some(surface);
        state.buffer = Some(buffer);
        state.ti = Some(ti);

        let deadline = Instant::now() + Duration::from_secs(5);
        while !state.configured && Instant::now() < deadline {
            event_queue
                .roundtrip(&mut state)
                .map_err(|e| format!("probe configure roundtrip failed: {e}"))?;
        }
        if !state.configured {
            return Err("timed out waiting for xdg_surface.configure".to_string());
        }

        Ok(Self {
            conn,
            event_queue,
            state,
            _pool: pool,
            _xdg_surface: xdg_surface,
            _toplevel: toplevel,
            _keyboard: keyboard,
        })
    }
}

impl ProbeOracle for TextInputV3Probe {
    fn snapshot(&mut self) -> Result<ProbeSnapshot, String> {
        let _ = self.event_queue.dispatch_pending(&mut self.state);
        Ok(self.state.snapshot())
    }

    fn reset(
        &mut self,
        text: &str,
        purpose: ContentPurpose,
        surrounding_enabled: bool,
        drop_delete_surrounding: bool,
    ) -> Result<(), String> {
        self.state.pending_commit_str = None;
        self.state.pending_delete_before = 0;
        self.state.pending_delete_after = 0;
        self.state.last_resynced_done_serial = None;

        if self.state.focused {
            self.state.suppress_ti_events = true;
            if let Some(ti) = &self.state.ti {
                ti.disable();
                ti.commit();
                self.state.commit_serial = self.state.commit_serial.wrapping_add(1);
            }
            let rt = self.event_queue.roundtrip(&mut self.state);
            self.state.suppress_ti_events = false;
            rt.map_err(|e| format!("probe disable reset roundtrip failed: {e}"))?;
        }

        self.state.text = text.to_string();
        self.state.cursor_chars = text.chars().count();
        self.state.anchor_chars = self.state.cursor_chars;
        self.state.purpose = purpose;
        self.state.surrounding_enabled = surrounding_enabled;
        self.state.drop_delete_surrounding = drop_delete_surrounding;
        self.state.last_ctrl_s_seen = false;
        self.state.send_ti_state();
        self.event_queue
            .roundtrip(&mut self.state)
            .map_err(|e| format!("probe reset roundtrip failed: {e}"))?;
        Ok(())
    }

    fn move_cursor(&mut self, cursor_chars: usize) -> Result<(), String> {
        let max_c = self.state.text.chars().count();
        self.state.cursor_chars = cursor_chars.min(max_c);
        self.state.anchor_chars = self.state.cursor_chars;
        self.state.send_ti_state();
        self.conn
            .flush()
            .map_err(|e| format!("probe move_cursor flush failed: {e}"))
    }

    fn pump(&mut self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.event_queue
                .roundtrip(&mut self.state)
                .map_err(|e| format!("probe pump roundtrip failed: {e}"))?;
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

/// Unix-socket JSONL listener for external toolkit probes (`--with-toolkits`).
pub struct UnixJsonlProbeServer {
    listener: UnixListener,
    pub path: PathBuf,
}

impl UnixJsonlProbeServer {
    pub fn bind(sock_path: &Path) -> Result<Self, String> {
        validate_unix_socket_path(sock_path)?;
        let _ = std::fs::remove_file(sock_path);
        let listener = UnixListener::bind(sock_path)
            .map_err(|e| format!("failed to bind probe socket {}: {e}", sock_path.display()))?;
        Ok(Self {
            listener,
            path: sock_path.to_path_buf(),
        })
    }

    pub fn accept_stream_timeout(&self, timeout: Duration) -> Result<UnixStream, String> {
        use std::os::unix::io::AsRawFd;

        let fd = self.listener.as_raw_fd();
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(format!(
                    "timed out waiting for connection on {}",
                    self.path.display()
                ));
            }
            let timeout_ms = remaining
                .as_millis()
                .clamp(1, i32::MAX as u128) as libc::c_int;
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(format!(
                    "poll failed on {}: {err}",
                    self.path.display()
                ));
            }
            if rc == 0 {
                return Err(format!(
                    "timed out waiting for connection on {}",
                    self.path.display()
                ));
            }
            if (pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL)) != 0
                && (pfd.revents & libc::POLLIN) == 0
            {
                return Err(format!(
                    "poll error revents={} on {}",
                    pfd.revents,
                    self.path.display()
                ));
            }
            break;
        }

        let (stream, _) = self
            .listener
            .accept()
            .map_err(|e| format!("accept failed on {}: {e}", self.path.display()))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
        Ok(stream)
    }

    pub fn accept_one_timeout(&self, timeout: Duration) -> Result<(ProbeCommand, UnixStream), String> {
        let stream = self.accept_stream_timeout(timeout)?;
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|e| format!("read ProbeCommand failed: {e}"))?;
        let cmd = serde_json::from_str::<ProbeCommand>(&line)
            .map_err(|e| format!("invalid ProbeCommand JSON '{line}': {e}"))?;
        Ok((cmd, stream))
    }

    pub fn accept_one(&self) -> Result<(ProbeCommand, UnixStream), String> {
        self.accept_one_timeout(Duration::from_secs(5))
    }

    pub fn accept_oracle_timeout(
        &self,
        timeout: Duration,
    ) -> Result<ExternalJsonlProbeOracle, String> {
        let stream = self.accept_stream_timeout(timeout)?;
        Ok(ExternalJsonlProbeOracle::new(stream))
    }
}

/// Bidirectional JSONL `ProbeOracle` over an accepted toolkit probe `UnixStream`.
pub struct ExternalJsonlProbeOracle {
    stream: UnixStream,
}

impl ExternalJsonlProbeOracle {
    pub fn new(stream: UnixStream) -> Self {
        Self { stream }
    }

    fn request(&mut self, cmd: &ProbeCommand) -> Result<ProbeSnapshot, String> {
        let mut line = serde_json::to_string(cmd)
            .map_err(|e| format!("failed to encode ProbeCommand: {e}"))?;
        line.push('\n');
        self.stream
            .write_all(line.as_bytes())
            .map_err(|e| format!("failed to write ProbeCommand: {e}"))?;
        self.stream
            .flush()
            .map_err(|e| format!("failed to flush ProbeCommand: {e}"))?;

        let mut reader = BufReader::new(&self.stream);
        let mut resp = String::new();
        reader
            .read_line(&mut resp)
            .map_err(|e| format!("failed to read ProbeSnapshot: {e}"))?;
        serde_json::from_str::<ProbeSnapshot>(&resp)
            .map_err(|e| format!("invalid ProbeSnapshot JSON '{resp}': {e}"))
    }
}

impl ProbeOracle for ExternalJsonlProbeOracle {
    fn snapshot(&mut self) -> Result<ProbeSnapshot, String> {
        self.request(&ProbeCommand::Snapshot)
    }

    fn reset(
        &mut self,
        text: &str,
        purpose: ContentPurpose,
        surrounding_enabled: bool,
        drop_delete_surrounding: bool,
    ) -> Result<(), String> {
        let _ = self.request(&ProbeCommand::Reset {
            text: text.to_string(),
            purpose,
            surrounding_enabled,
            drop_delete_surrounding,
        })?;
        Ok(())
    }

    fn move_cursor(&mut self, cursor_chars: usize) -> Result<(), String> {
        let _ = self.request(&ProbeCommand::SetCursor { cursor_chars })?;
        Ok(())
    }

    fn pump(&mut self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        let slice = Duration::from_millis(15);
        while Instant::now() < deadline {
            let rem = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(rem.min(slice));
            let _ = self.snapshot()?;
        }
        Ok(())
    }
}

impl Drop for UnixJsonlProbeServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// JSONL client talking to external GTK4 / Qt6 / `smartkey-gui` toolkit probes.
pub struct UnixJsonlProbeClient {
    stream: UnixStream,
}

impl UnixJsonlProbeClient {
    pub fn connect(sock_path: &Path) -> Result<Self, String> {
        validate_unix_socket_path(sock_path)?;
        let stream = UnixStream::connect(sock_path).map_err(|e| {
            format!(
                "failed to connect probe socket {}: {e}",
                sock_path.display()
            )
        })?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        Ok(Self { stream })
    }

    pub fn send(&mut self, cmd: &ProbeCommand) -> Result<ProbeSnapshot, String> {
        let mut line = serde_json::to_string(cmd)
            .map_err(|e| format!("failed to encode ProbeCommand: {e}"))?;
        line.push('\n');
        self.stream
            .write_all(line.as_bytes())
            .map_err(|e| format!("failed to write ProbeCommand: {e}"))?;
        self.stream
            .flush()
            .map_err(|e| format!("failed to flush ProbeCommand: {e}"))?;

        let mut reader = BufReader::new(&self.stream);
        let mut resp = String::new();
        reader
            .read_line(&mut resp)
            .map_err(|e| format!("failed to read ProbeSnapshot: {e}"))?;
        serde_json::from_str::<ProbeSnapshot>(&resp)
            .map_err(|e| format!("invalid ProbeSnapshot JSON '{resp}': {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memfd_with_nul_terminated(contents: &str) -> (OwnedFd, u32) {
        let mut bytes = contents.as_bytes().to_vec();
        bytes.push(0);
        let fd = create_shm_buffer_fd(bytes.len()).expect("memfd_create failed");
        let mut file = std::fs::File::from(fd);
        file.write_all(&bytes).expect("write keymap memfd failed");
        let size = bytes.len() as u32;
        (file.into(), size)
    }

    #[test]
    fn xkb_keymap_decoder_decodes_lotus_unicode_memfd_and_restores_us_layout() {
        let mut decoder = XkbKeymapDecoder::default();
        let lotus_keymap = r#"xkb_keymap {
xkb_keycodes "lotus_virtual" {
    minimum = 8;
    maximum = 255;
    <K00> = 10;
    <K01> = 11;
    <K02> = 12;
    <BKSP> = 22;
    <LEFT> = 113;
    <DELE> = 119;
};
xkb_types "lotus_virtual" {
    type "LOTUS_LITERAL" {
        modifiers = Shift + Lock;
        map[None] = Level1;
        map[Shift] = Level1;
        map[Lock] = Level1;
        map[Shift+Lock] = Level1;
        level_name[Level1] = "Base";
    };
    type "ONE_LEVEL" {
        modifiers = None;
        map[None] = Level1;
        level_name[Level1] = "Any";
    };
};
xkb_compatibility "minimal" {
    interpret Any+AnyOf(all) { action = SetMods(modifiers=modMapMods,clearLocks); };
};
xkb_symbols "lotus_virtual" {
    name[Group1] = "Lotus Virtual";
    key <K00> { type="LOTUS_LITERAL", [ U1EBF ] };
    key <K01> { type="LOTUS_LITERAL", [ U00E0 ] };
    key <K02> { type="LOTUS_LITERAL", [ U0111 ] };
    key <BKSP> { type="ONE_LEVEL", [ BackSpace ] };
    key <LEFT> { type="ONE_LEVEL", [ Left ] };
    key <DELE> { type="ONE_LEVEL", [ Delete ] };
};
};
"#;
        let (lotus_fd, lotus_size) = memfd_with_nul_terminated(lotus_keymap);
        assert!(decoder.load_keymap_fd(lotus_fd.as_raw_fd(), lotus_size));
        assert!(decoder.has_keymap());

        decoder.update_modifiers(0, 0, 0, 0);
        assert_eq!(decoder.key_utf8(2).as_deref(), Some("ế"));
        assert_eq!(decoder.key_utf8(3).as_deref(), Some("à"));
        assert_eq!(decoder.key_utf8(4).as_deref(), Some("đ"));

        // Shift + Lock must stay at Level1 under LOTUS_LITERAL.
        decoder.update_modifiers(1, 0, 2, 0);
        assert_eq!(decoder.key_utf8(2).as_deref(), Some("ế"));
        assert_eq!(decoder.key_utf8(3).as_deref(), Some("à"));
        assert_eq!(decoder.key_utf8(4).as_deref(), Some("đ"));

        assert_eq!(decoder.key_sym(14), Some(XKB_KEY_BACKSPACE));
        assert_eq!(decoder.key_sym(105), Some(XKB_KEY_LEFT));
        assert_eq!(decoder.key_sym(111), Some(XKB_KEY_DELETE));

        // Unmapped keys must return None/empty rather than corrupt ASCII fallback.
        assert!(decoder.key_utf8(119).is_none_or(|s| s.is_empty()));
        assert!(decoder.key_utf8(42).is_none_or(|s| s.is_empty()));

        // Restore compositor US layout.
        let (us_fd, us_size) = memfd_with_nul_terminated(crate::wayland_vk::US_EVDEV_XKB_KEYMAP);
        assert!(decoder.load_keymap_fd(us_fd.as_raw_fd(), us_size));
        assert!(decoder.has_keymap());

        decoder.update_modifiers(0, 0, 0, 0);
        assert_eq!(decoder.key_utf8(30).as_deref(), Some("a"));

        decoder.update_modifiers(1, 0, 0, 0);
        assert_eq!(decoder.key_utf8(30).as_deref(), Some("A"));
    }
}
