//! Persistent `zwp_virtual_keyboard_v1` key injector using an embedded US `evdev` XKB v1 keymap.
#![cfg(target_os = "linux")]

use crate::traits::{KeyChord, KeyInjector};
use std::io::Write;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};
use wayland_client::protocol::{wl_keyboard, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

/// Minimal self-contained US `evdev` XKB v1 keymap uploaded once per session via `memfd_create`.
pub const US_EVDEV_XKB_KEYMAP: &str = r#"xkb_keymap {
xkb_keycodes "evdev_minimal" {
    minimum = 8;
    maximum = 255;
    <ESC>  = 9;
    <AE01> = 10; <AE02> = 11; <AE03> = 12; <AE04> = 13; <AE05> = 14;
    <AE06> = 15; <AE07> = 16; <AE08> = 17; <AE09> = 18; <AE10> = 19;
    <AE11> = 20; <AE12> = 21; <BKSP> = 22; <TAB>  = 23;
    <AD01> = 24; <AD02> = 25; <AD03> = 26; <AD04> = 27; <AD05> = 28;
    <AD06> = 29; <AD07> = 30; <AD08> = 31; <AD09> = 32; <AD10> = 33;
    <AD11> = 34; <AD12> = 35; <RTRN> = 36; <LCTL> = 37;
    <AC01> = 38; <AC02> = 39; <AC03> = 40; <AC04> = 41; <AC05> = 42;
    <AC06> = 43; <AC07> = 44; <AC08> = 45; <AC09> = 46; <AC10> = 47;
    <AC11> = 48; <TLDE> = 49; <LFSH> = 50; <BKSL> = 51;
    <AB01> = 52; <AB02> = 53; <AB03> = 54; <AB04> = 55; <AB05> = 56;
    <AB06> = 57; <AB07> = 58; <AB08> = 59; <AB09> = 60; <AB10> = 61;
    <RTSH> = 62; <LALT> = 64; <SPCE> = 65; <LEFT> = 113; <RGHT> = 114;
};
xkb_types "minimal" {
    type "ONE_LEVEL" { modifiers = None; map[None] = Level1; level_name[Level1] = "Any"; };
    type "ALPHABETIC" {
        modifiers = Shift;
        map[None] = Level1; map[Shift] = Level2;
        level_name[Level1] = "Base"; level_name[Level2] = "Shift";
    };
    type "TWO_LEVEL" {
        modifiers = Shift;
        map[None] = Level1; map[Shift] = Level2;
        level_name[Level1] = "Base"; level_name[Level2] = "Shift";
    };
};
xkb_compatibility "minimal" {
    interpret Shift_L { action = SetMods(modifiers=Shift); };
    interpret Shift_R { action = SetMods(modifiers=Shift); };
    interpret Control_L { action = SetMods(modifiers=Control); };
    interpret Alt_L { action = SetMods(modifiers=Mod1); };
};
xkb_symbols "us_minimal" {
    name[Group1] = "English (US)";
    key <ESC>  { [ Escape ] };
    key <AE01> { [ 1, exclam ] };       key <AE02> { [ 2, at ] };
    key <AE03> { [ 3, numbersign ] };   key <AE04> { [ 4, dollar ] };
    key <AE05> { [ 5, percent ] };      key <AE06> { [ 6, asciicircum ] };
    key <AE07> { [ 7, ampersand ] };    key <AE08> { [ 8, asterisk ] };
    key <AE09> { [ 9, parenleft ] };    key <AE10> { [ 0, parenright ] };
    key <AE11> { [ minus, underscore ] }; key <AE12> { [ equal, plus ] };
    key <BKSP> { [ BackSpace ] };       key <TAB>  { [ Tab ] };
    key <AD01> { [ q, Q ] }; key <AD02> { [ w, W ] }; key <AD03> { [ e, E ] };
    key <AD04> { [ r, R ] }; key <AD05> { [ t, T ] }; key <AD06> { [ y, Y ] };
    key <AD07> { [ u, U ] }; key <AD08> { [ i, I ] }; key <AD09> { [ o, O ] };
    key <AD10> { [ p, P ] }; key <AD11> { [ bracketleft, braceleft ] };
    key <AD12> { [ bracketright, braceright ] }; key <RTRN> { [ Return ] };
    key <LCTL> { [ Control_L ] };
    key <AC01> { [ a, A ] }; key <AC02> { [ s, S ] }; key <AC03> { [ d, D ] };
    key <AC04> { [ f, F ] }; key <AC05> { [ g, G ] }; key <AC06> { [ h, H ] };
    key <AC07> { [ j, J ] }; key <AC08> { [ k, K ] }; key <AC09> { [ l, L ] };
    key <AC10> { [ semicolon, colon ] }; key <AC11> { [ apostrophe, quotedbl ] };
    key <TLDE> { [ grave, asciitilde ] }; key <LFSH> { [ Shift_L ] };
    key <BKSL> { [ backslash, bar ] };
    key <AB01> { [ z, Z ] }; key <AB02> { [ x, X ] }; key <AB03> { [ c, C ] };
    key <AB04> { [ v, V ] }; key <AB05> { [ b, B ] }; key <AB06> { [ n, N ] };
    key <AB07> { [ m, M ] }; key <AB08> { [ comma, less ] };
    key <AB09> { [ period, greater ] }; key <AB10> { [ slash, question ] };
    key <RTSH> { [ Shift_R ] }; key <LALT> { [ Alt_L ] }; key <SPCE> { [ space ] };
    key <LEFT> { [ Left ] }; key <RGHT> { [ Right ] };
    modifier_map Shift   { <LFSH>, <RTSH> };
    modifier_map Control { <LCTL> };
    modifier_map Mod1    { <LALT> };
};
};
"#;

pub const MOD_SHIFT: u32 = 1;
pub const MOD_CTRL: u32 = 4;
pub const MOD_ALT: u32 = 8;

pub const EVDEV_BACKSPACE: u32 = 14;
pub const EVDEV_TAB: u32 = 15;
pub const EVDEV_ENTER: u32 = 28;
pub const EVDEV_LCTRL: u32 = 29;
pub const EVDEV_LSHIFT: u32 = 42;
pub const EVDEV_LALT: u32 = 56;
pub const EVDEV_SPACE: u32 = 57;
pub const EVDEV_KEY_S: u32 = 31;
pub const EVDEV_KEY_Z: u32 = 44;

/// Maps printable ASCII characters to `(evdev_keycode, needs_shift)`.
pub fn ascii_to_evdev(ch: char) -> Option<(u32, bool)> {
    match ch {
        '1' => Some((2, false)),
        '!' => Some((2, true)),
        '2' => Some((3, false)),
        '@' => Some((3, true)),
        '3' => Some((4, false)),
        '#' => Some((4, true)),
        '4' => Some((5, false)),
        '$' => Some((5, true)),
        '5' => Some((6, false)),
        '%' => Some((6, true)),
        '6' => Some((7, false)),
        '^' => Some((7, true)),
        '7' => Some((8, false)),
        '&' => Some((8, true)),
        '8' => Some((9, false)),
        '*' => Some((9, true)),
        '9' => Some((10, false)),
        '(' => Some((10, true)),
        '0' => Some((11, false)),
        ')' => Some((11, true)),
        '-' => Some((12, false)),
        '_' => Some((12, true)),
        '=' => Some((13, false)),
        '+' => Some((13, true)),
        '\t' => Some((EVDEV_TAB, false)),
        'q' => Some((16, false)),
        'Q' => Some((16, true)),
        'w' => Some((17, false)),
        'W' => Some((17, true)),
        'e' => Some((18, false)),
        'E' => Some((18, true)),
        'r' => Some((19, false)),
        'R' => Some((19, true)),
        't' => Some((20, false)),
        'T' => Some((20, true)),
        'y' => Some((21, false)),
        'Y' => Some((21, true)),
        'u' => Some((22, false)),
        'U' => Some((22, true)),
        'i' => Some((23, false)),
        'I' => Some((23, true)),
        'o' => Some((24, false)),
        'O' => Some((24, true)),
        'p' => Some((25, false)),
        'P' => Some((25, true)),
        '[' => Some((26, false)),
        '{' => Some((26, true)),
        ']' => Some((27, false)),
        '}' => Some((27, true)),
        '\n' => Some((EVDEV_ENTER, false)),
        'a' => Some((30, false)),
        'A' => Some((30, true)),
        's' => Some((31, false)),
        'S' => Some((31, true)),
        'd' => Some((32, false)),
        'D' => Some((32, true)),
        'f' => Some((33, false)),
        'F' => Some((33, true)),
        'g' => Some((34, false)),
        'G' => Some((34, true)),
        'h' => Some((35, false)),
        'H' => Some((35, true)),
        'j' => Some((36, false)),
        'J' => Some((36, true)),
        'k' => Some((37, false)),
        'K' => Some((37, true)),
        'l' => Some((38, false)),
        'L' => Some((38, true)),
        ';' => Some((39, false)),
        ':' => Some((39, true)),
        '\'' => Some((40, false)),
        '"' => Some((40, true)),
        '`' => Some((41, false)),
        '~' => Some((41, true)),
        '\\' => Some((43, false)),
        '|' => Some((43, true)),
        'z' => Some((44, false)),
        'Z' => Some((44, true)),
        'x' => Some((45, false)),
        'X' => Some((45, true)),
        'c' => Some((46, false)),
        'C' => Some((46, true)),
        'v' => Some((47, false)),
        'V' => Some((47, true)),
        'b' => Some((48, false)),
        'B' => Some((48, true)),
        'n' => Some((49, false)),
        'N' => Some((49, true)),
        'm' => Some((50, false)),
        'M' => Some((50, true)),
        ',' => Some((51, false)),
        '<' => Some((51, true)),
        '.' => Some((52, false)),
        '>' => Some((52, true)),
        '/' => Some((53, false)),
        '?' => Some((53, true)),
        ' ' => Some((EVDEV_SPACE, false)),
        _ => None,
    }
}

/// Maps a Linux `evdev` keycode and Shift state to a printable ASCII character.
pub fn evdev_to_ascii(key: u32, shift: bool) -> Option<char> {
    let ch = match key {
        2 => if shift { '!' } else { '1' },
        3 => if shift { '@' } else { '2' },
        4 => if shift { '#' } else { '3' },
        5 => if shift { '$' } else { '4' },
        6 => if shift { '%' } else { '5' },
        7 => if shift { '^' } else { '6' },
        8 => if shift { '&' } else { '7' },
        9 => if shift { '*' } else { '8' },
        10 => if shift { '(' } else { '9' },
        11 => if shift { ')' } else { '0' },
        12 => if shift { '_' } else { '-' },
        13 => if shift { '+' } else { '=' },
        EVDEV_TAB => '\t',
        16 => 'q',
        17 => 'w',
        18 => 'e',
        19 => 'r',
        20 => 't',
        21 => 'y',
        22 => 'u',
        23 => 'i',
        24 => 'o',
        25 => 'p',
        26 => if shift { '{' } else { '[' },
        27 => if shift { '}' } else { ']' },
        EVDEV_ENTER => '\n',
        30 => 'a',
        31 => 's',
        32 => 'd',
        33 => 'f',
        34 => 'g',
        35 => 'h',
        36 => 'j',
        37 => 'k',
        38 => 'l',
        39 => if shift { ':' } else { ';' },
        40 => if shift { '"' } else { '\'' },
        41 => if shift { '~' } else { '`' },
        43 => if shift { '|' } else { '\\' },
        44 => 'z',
        45 => 'x',
        46 => 'c',
        47 => 'v',
        48 => 'b',
        49 => 'n',
        50 => 'm',
        51 => if shift { '<' } else { ',' },
        52 => if shift { '>' } else { '.' },
        53 => if shift { '?' } else { '/' },
        EVDEV_SPACE => ' ',
        _ => return None,
    };
    Some(if shift && ch.is_ascii_lowercase() {
        ch.to_ascii_uppercase()
    } else {
        ch
    })
}

fn create_keymap_memfd(keymap: &str) -> Result<(OwnedFd, u32), String> {
    let bytes = keymap.as_bytes();
    let len_with_nul = bytes.len() + 1;
    let raw_fd = unsafe {
        libc::memfd_create(
            c"smartkey-e2e-xkb".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if raw_fd < 0 {
        return Err(format!(
            "memfd_create failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    let mut file = std::fs::File::from(fd);
    file.write_all(bytes)
        .and_then(|()| file.write_all(&[0]))
        .map_err(|e| format!("failed writing keymap memfd: {e}"))?;
    let owned: OwnedFd = file.into();
    Ok((owned, len_with_nul as u32))
}

#[derive(Default)]
struct VkState {
    seat: Option<wl_seat::WlSeat>,
    manager: Option<ZwpVirtualKeyboardManagerV1>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for VkState {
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
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(registry.bind(name, version.min(7), qh, ()));
                }
                "zwp_virtual_keyboard_manager_v1" if state.manager.is_none() => {
                    state.manager = Some(registry.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for VkState {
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

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for VkState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardManagerV1,
        _: wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_manager_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for VkState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardV1,
        _: wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// Persistent single-instance Wayland virtual keyboard injector.
pub struct WaylandVkInjector {
    conn: Connection,
    event_queue: EventQueue<VkState>,
    state: VkState,
    vk: ZwpVirtualKeyboardV1,
    origin: Instant,
    active_mods: u32,
}

impl WaylandVkInjector {
    pub fn connect(socket_path: &Path) -> Result<Self, String> {
        let stream = std::os::unix::net::UnixStream::connect(socket_path).map_err(|e| {
            format!(
                "failed to connect to Wayland socket {}: {e}",
                socket_path.display()
            )
        })?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let conn = Connection::from_socket(stream)
            .map_err(|e| format!("Wayland Connection::from_socket failed: {e}"))?;
        let mut event_queue = conn.new_event_queue();
        let qh = event_queue.handle();
        let display = conn.display();
        let _registry = display.get_registry(&qh, ());
        let mut state = VkState::default();

        event_queue
            .roundtrip(&mut state)
            .map_err(|e| format!("Wayland registry roundtrip failed: {e}"))?;
        let seat = state
            .seat
            .clone()
            .ok_or_else(|| "compositor did not advertise wl_seat".to_string())?;
        let manager = state
            .manager
            .clone()
            .ok_or_else(|| "compositor did not advertise zwp_virtual_keyboard_manager_v1".to_string())?;

        let vk = manager.create_virtual_keyboard(&seat, &qh, ());
        let (keymap_fd, keymap_size) = create_keymap_memfd(US_EVDEV_XKB_KEYMAP)?;
        vk.keymap(
            wl_keyboard::KeymapFormat::XkbV1 as u32,
            keymap_fd.as_fd(),
            keymap_size,
        );
        event_queue
            .roundtrip(&mut state)
            .map_err(|e| format!("virtual keyboard keymap roundtrip failed: {e}"))?;

        Ok(Self {
            conn,
            event_queue,
            state,
            vk,
            origin: Instant::now(),
            active_mods: 0,
        })
    }

    fn timestamp_ms(&self) -> u32 {
        self.origin.elapsed().as_millis() as u32
    }

    fn roundtrip(&mut self) -> Result<(), String> {
        self.event_queue
            .roundtrip(&mut self.state)
            .map_err(|e| format!("vk roundtrip failed: {e}"))?;
        Ok(())
    }

    fn send_key(&self, evdev_key: u32, pressed: bool) -> Result<(), String> {
        let state = if pressed { 1u32 } else { 0u32 };
        self.vk.key(self.timestamp_ms(), evdev_key, state);
        self.conn
            .flush()
            .map_err(|e| format!("vk.key flush failed: {e}"))
    }

    fn set_modifiers(&mut self, mods: u32) -> Result<(), String> {
        self.active_mods = mods;
        self.vk.modifiers(mods, 0, 0, 0);
        self.conn
            .flush()
            .map_err(|e| format!("vk.modifiers flush failed: {e}"))
    }
}

impl KeyInjector for WaylandVkInjector {
    fn send_chord(&mut self, chord: KeyChord) -> Result<(), String> {
        struct ModifierResetGuard<'a> {
            inj: &'a mut WaylandVkInjector,
            armed: bool,
        }
        impl Drop for ModifierResetGuard<'_> {
            fn drop(&mut self) {
                if self.armed {
                    let _ = self.inj.reset_modifiers();
                }
            }
        }

        let mut guard = ModifierResetGuard {
            inj: self,
            armed: chord.mods != 0,
        };

        if chord.mods & MOD_CTRL != 0 {
            guard.inj.active_mods |= MOD_CTRL;
            guard.inj.send_key(EVDEV_LCTRL, true)?;
        }
        if chord.mods & MOD_ALT != 0 {
            guard.inj.active_mods |= MOD_ALT;
            guard.inj.send_key(EVDEV_LALT, true)?;
        }
        if chord.mods & MOD_SHIFT != 0 {
            guard.inj.active_mods |= MOD_SHIFT;
            guard.inj.send_key(EVDEV_LSHIFT, true)?;
        }
        if chord.mods != 0 {
            guard.inj.set_modifiers(chord.mods)?;
            guard.inj.roundtrip()?;
        }

        let inner_res = (|| {
            guard.inj.send_key(chord.evdev_key, true)?;
            guard.inj.roundtrip()?;
            if chord.hold_ms > 0 {
                thread::sleep(Duration::from_millis(chord.hold_ms));
            }
            guard.inj.send_key(chord.evdev_key, false)?;
            guard.inj.roundtrip()
        })();

        let reset_res = if chord.mods != 0 {
            let res = guard.inj.reset_modifiers();
            if res.is_ok() {
                guard.armed = false;
            }
            res
        } else {
            guard.armed = false;
            Ok(())
        };
        inner_res.and(reset_res)
    }

    fn type_ascii(&mut self, text: &str, inter_key_ms: u64) -> Result<(), String> {
        for (idx, ch) in text.chars().enumerate() {
            if idx > 0 && inter_key_ms > 0 {
                thread::sleep(Duration::from_millis(inter_key_ms));
            }
            let (evdev_key, shift) = ascii_to_evdev(ch)
                .ok_or_else(|| format!("unsupported ASCII character in injector: {ch:?}"))?;
            self.send_chord(KeyChord {
                mods: if shift { MOD_SHIFT } else { 0 },
                evdev_key,
                hold_ms: 0,
            })?;
        }
        Ok(())
    }

    fn reset_modifiers(&mut self) -> Result<(), String> {
        if self.active_mods & MOD_SHIFT != 0 {
            let _ = self.send_key(EVDEV_LSHIFT, false);
        }
        if self.active_mods & MOD_ALT != 0 {
            let _ = self.send_key(EVDEV_LALT, false);
        }
        if self.active_mods & MOD_CTRL != 0 {
            let _ = self.send_key(EVDEV_LCTRL, false);
        }
        self.set_modifiers(0)?;
        self.roundtrip()
    }
}

impl Drop for WaylandVkInjector {
    fn drop(&mut self) {
        let _ = self.reset_modifiers();
        self.vk.destroy();
        let _ = self.conn.flush();
    }
}
