use mk::input::daemon;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};

const UINPUT_NAME: &str = "mk-virtual-keyboard";

/// Daemon protocol version, reported via the `VERSION` command (`OK:<n>`).
/// Bump when adding/removing protocol commands so `mk doctor` can spot a
/// stale daemon binary shadowing a newer client.
const PROTOCOL_VERSION: u32 = 1;

// Linux input event codes
const EV_KEY: u16 = 0x01;
const EV_SYN: u16 = 0x00;
const SYN_REPORT: u16 = 0x00;
const KEY_A: u16 = 30;
const KEY_B: u16 = 48;
const KEY_C: u16 = 46;
const KEY_D: u16 = 32;
const KEY_E: u16 = 18;
const KEY_F: u16 = 33;
const KEY_G: u16 = 34;
const KEY_H: u16 = 35;
const KEY_I: u16 = 23;
const KEY_J: u16 = 36;
const KEY_K: u16 = 37;
const KEY_L: u16 = 38;
const KEY_M: u16 = 50;
const KEY_N: u16 = 49;
const KEY_O: u16 = 24;
const KEY_P: u16 = 25;
const KEY_Q: u16 = 16;
const KEY_R: u16 = 19;
const KEY_S: u16 = 31;
const KEY_T: u16 = 20;
const KEY_U: u16 = 22;
const KEY_V: u16 = 47;
const KEY_W: u16 = 17;
const KEY_X: u16 = 45;
const KEY_Y: u16 = 21;
const KEY_Z: u16 = 44;
const KEY_1: u16 = 2;
const KEY_2: u16 = 3;
const KEY_3: u16 = 4;
const KEY_4: u16 = 5;
const KEY_5: u16 = 6;
const KEY_6: u16 = 7;
const KEY_7: u16 = 8;
const KEY_8: u16 = 9;
const KEY_9: u16 = 10;
const KEY_0: u16 = 11;
const KEY_ENTER: u16 = 28;
const KEY_ESC: u16 = 1;
const KEY_BACKSPACE: u16 = 14;
const KEY_TAB: u16 = 15;
const KEY_SPACE: u16 = 57;
const KEY_DELETE: u16 = 111;
const KEY_UP: u16 = 103;
const KEY_DOWN: u16 = 108;
const KEY_LEFT: u16 = 105;
const KEY_RIGHT: u16 = 106;
const KEY_LEFTCTRL: u16 = 29;
const KEY_LEFTALT: u16 = 56;
const KEY_RIGHTALT: u16 = 100;
const KEY_102ND: u16 = 86;
const KEY_LEFTSHIFT: u16 = 42;
const KEY_LEFTMETA: u16 = 125;
const KEY_F1: u16 = 59;
const KEY_F2: u16 = 60;
const KEY_F3: u16 = 61;
const KEY_F4: u16 = 62;
const KEY_F5: u16 = 63;
const KEY_F6: u16 = 64;
const KEY_F7: u16 = 65;
const KEY_F8: u16 = 66;
const KEY_F9: u16 = 67;
const KEY_F10: u16 = 68;
const KEY_F11: u16 = 87;
const KEY_F12: u16 = 88;
const KEY_F13: u16 = 183;
const KEY_F14: u16 = 184;
const KEY_F15: u16 = 185;
const KEY_MINUS: u16 = 12;
const KEY_EQUAL: u16 = 13;
const KEY_LEFTBRACE: u16 = 26;
const KEY_RIGHTBRACE: u16 = 27;
const KEY_SEMICOLON: u16 = 39;
const KEY_APOSTROPHE: u16 = 40;
const KEY_GRAVE: u16 = 41;
const KEY_BACKSLASH: u16 = 43;
const KEY_COMMA: u16 = 51;
const KEY_DOT: u16 = 52;
const KEY_SLASH: u16 = 53;

const EV_ABS: u16 = 0x03;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;

const EV_REL: u16 = 0x02;
const REL_WHEEL: u16 = 0x08;
const REL_HWHEEL: u16 = 0x06;

// uinput constants
const UINPUT_MAX_NAME_SIZE: usize = 80;
const UI_SET_EVBIT: libc::c_ulong = 0x40045564;  // _IOW('U', 100, int)
const UI_SET_KEYBIT: libc::c_ulong = 0x40045565; // _IOW('U', 101, int)
const UI_SET_RELBIT: libc::c_ulong = 0x40045566; // _IOW('U', 102, int)
const UI_SET_ABSBIT: libc::c_ulong = 0x40045567; // _IOW('U', 103, int)
const UI_DEV_SETUP: libc::c_ulong = 0x405c5503;  // _IOW('U', 3, struct uinput_setup)
const UI_DEV_CREATE: libc::c_ulong = 0x5501;     // _IO('U', 1) — takes NO argument
const UI_ABS_SETUP: libc::c_ulong = 0x401c5504;  // _IOW('U', 4, struct uinput_abs_setup)

#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    absinfo: InputAbsinfo,
}

#[repr(C)]
struct InputAbsinfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}


// struct uinput_setup — passed to ioctl(UI_DEV_SETUP) on kernel >= 4.5.
// Modern flow: UI_SET_*BIT -> UI_DEV_SETUP(&setup) -> UI_DEV_CREATE (no arg).
// UI_DEV_CREATE itself takes no argument and only succeeds once the device
// state is SETUP_COMPLETE, which UI_DEV_SETUP establishes. Passing the struct
// straight to UI_DEV_CREATE (the old assumption) leaves the device unconfigured
// and the kernel returns EINVAL.
#[repr(C)]
struct UinputSetup {
    id: UinputId,
    name: [u8; UINPUT_MAX_NAME_SIZE],
    ff_effects_max: u32,
}

#[repr(C)]
struct UinputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct InputEvent {
    time: Timeval,
    type_: u16,
    code: u16,
    value: i32,
}

#[repr(C)]
struct Timeval {
    tv_sec: libc::time_t,
    tv_usec: libc::suseconds_t,
}

fn char_to_keycode(c: char) -> Option<(u16, bool)> {
    // Returns (keycode, needs_shift)
    match c {
        // evdev letter keycodes are NOT sequential (KEY_A=30 but KEY_B=48),
        // so map each letter by name instead of doing KEY_A + offset.
        'a'..='z' => keyname_to_keycode(&c.to_string()).map(|k| (k, false)),
        'A'..='Z' => keyname_to_keycode(&c.to_ascii_lowercase().to_string()).map(|k| (k, true)),
        '1'..='9' => Some((KEY_1 + (c as u16 - '1' as u16), false)),
        '0' => Some((KEY_0, false)),
        ' ' => Some((KEY_SPACE, false)),
        '-' => Some((KEY_MINUS, false)),
        '=' => Some((KEY_EQUAL, false)),
        '[' => Some((KEY_LEFTBRACE, false)),
        ']' => Some((KEY_RIGHTBRACE, false)),
        ';' => Some((KEY_SEMICOLON, false)),
        '\'' => Some((KEY_APOSTROPHE, false)),
        '`' => Some((KEY_GRAVE, false)),
        '\\' => Some((KEY_BACKSLASH, false)),
        ',' => Some((KEY_COMMA, false)),
        '.' => Some((KEY_DOT, false)),
        '/' => Some((KEY_SLASH, false)),
        '!' => Some((KEY_1, true)),
        '@' => Some((KEY_2, true)),
        '#' => Some((KEY_3, true)),
        '$' => Some((KEY_4, true)),
        '%' => Some((KEY_5, true)),
        '^' => Some((KEY_6, true)),
        '&' => Some((KEY_7, true)),
        '*' => Some((KEY_8, true)),
        '(' => Some((KEY_9, true)),
        ')' => Some((KEY_0, true)),
        '_' => Some((KEY_MINUS, true)),
        '+' => Some((KEY_EQUAL, true)),
        '{' => Some((KEY_LEFTBRACE, true)),
        '}' => Some((KEY_RIGHTBRACE, true)),
        ':' => Some((KEY_SEMICOLON, true)),
        '"' => Some((KEY_APOSTROPHE, true)),
        '~' => Some((KEY_GRAVE, true)),
        '|' => Some((KEY_BACKSLASH, true)),
        '<' => Some((KEY_COMMA, true)),
        '>' => Some((KEY_DOT, true)),
        '?' => Some((KEY_SLASH, true)),
        '\t' => Some((KEY_TAB, false)),
        '\n' => Some((KEY_ENTER, false)),
        _ => None,
    }
}

fn keyname_to_keycode(name: &str) -> Option<u16> {
    match name.to_lowercase().as_str() {
        "a" => Some(KEY_A),
        "b" => Some(KEY_B),
        "c" => Some(KEY_C),
        "d" => Some(KEY_D),
        "e" => Some(KEY_E),
        "f" => Some(KEY_F),
        "g" => Some(KEY_G),
        "h" => Some(KEY_H),
        "i" => Some(KEY_I),
        "j" => Some(KEY_J),
        "k" => Some(KEY_K),
        "l" => Some(KEY_L),
        "m" => Some(KEY_M),
        "n" => Some(KEY_N),
        "o" => Some(KEY_O),
        "p" => Some(KEY_P),
        "q" => Some(KEY_Q),
        "r" => Some(KEY_R),
        "s" => Some(KEY_S),
        "t" => Some(KEY_T),
        "u" => Some(KEY_U),
        "v" => Some(KEY_V),
        "w" => Some(KEY_W),
        "x" => Some(KEY_X),
        "y" => Some(KEY_Y),
        "z" => Some(KEY_Z),
        "1" => Some(KEY_1),
        "2" => Some(KEY_2),
        "3" => Some(KEY_3),
        "4" => Some(KEY_4),
        "5" => Some(KEY_5),
        "6" => Some(KEY_6),
        "7" => Some(KEY_7),
        "8" => Some(KEY_8),
        "9" => Some(KEY_9),
        "0" => Some(KEY_0),
        "enter" | "return" => Some(KEY_ENTER),
        "esc" | "escape" => Some(KEY_ESC),
        "backspace" => Some(KEY_BACKSPACE),
        "tab" => Some(KEY_TAB),
        "space" => Some(KEY_SPACE),
        "delete" | "del" => Some(KEY_DELETE),
        "up" => Some(KEY_UP),
        "down" => Some(KEY_DOWN),
        "left" => Some(KEY_LEFT),
        "right" => Some(KEY_RIGHT),
        "f1" => Some(KEY_F1),
        "f2" => Some(KEY_F2),
        "f3" => Some(KEY_F3),
        "f4" => Some(KEY_F4),
        "f5" => Some(KEY_F5),
        "f6" => Some(KEY_F6),
        "f7" => Some(KEY_F7),
        "f8" => Some(KEY_F8),
        "f9" => Some(KEY_F9),
        "f10" => Some(KEY_F10),
        "f11" => Some(KEY_F11),
        "f12" => Some(KEY_F12),
        "f13" => Some(KEY_F13),
        "f14" => Some(KEY_F14),
        "f15" => Some(KEY_F15),
        "-" | "minus" => Some(KEY_MINUS),
        "=" | "equal" => Some(KEY_EQUAL),
        "[" | "leftbrace" => Some(KEY_LEFTBRACE),
        "]" | "rightbrace" => Some(KEY_RIGHTBRACE),
        ";" | "semicolon" => Some(KEY_SEMICOLON),
        "'" | "apostrophe" => Some(KEY_APOSTROPHE),
        "`" | "grave" => Some(KEY_GRAVE),
        "\\" | "backslash" => Some(KEY_BACKSLASH),
        "," | "comma" => Some(KEY_COMMA),
        "." | "dot" => Some(KEY_DOT),
        "/" | "slash" => Some(KEY_SLASH),
        "102nd" => Some(KEY_102ND),
        _ => None,
    }
}

fn modifier_to_keycode(name: &str) -> Option<u16> {
    match name.to_lowercase().as_str() {
        "ctrl" | "control" => Some(KEY_LEFTCTRL),
        "alt" | "meta" => Some(KEY_LEFTALT),
        "altgr" => Some(KEY_RIGHTALT),
        "shift" => Some(KEY_LEFTSHIFT),
        "super" | "win" | "logo" => Some(KEY_LEFTMETA),
        _ => None,
    }
}

struct UinputDevice {
    fd: libc::c_int,
    last_x: i32,
    last_y: i32,
}

impl UinputDevice {
    fn create() -> Result<Self, String> {
        unsafe {
            let fd = libc::open(
                b"/dev/uinput\0".as_ptr() as *const libc::c_char,
                libc::O_RDWR | libc::O_NONBLOCK,
            );
            if fd < 0 {
                return Err(format!("Failed to open /dev/uinput: {}", std::io::Error::last_os_error()));
            }

            // Enable EV_KEY
            if libc::ioctl(fd, UI_SET_EVBIT, EV_KEY as libc::c_uint) < 0 {
                libc::close(fd);
                return Err("Failed to set EV_KEY".into());
            }

            // Enable EV_ABS
            if libc::ioctl(fd, UI_SET_EVBIT, EV_ABS as libc::c_uint) < 0 {
                libc::close(fd);
                return Err("Failed to set EV_ABS".into());
            }

            // Enable EV_REL
            if libc::ioctl(fd, UI_SET_EVBIT, EV_REL as libc::c_uint) < 0 {
                libc::close(fd);
                return Err("Failed to set EV_REL".into());
            }

            // Enable all key codes we need
            let all_keys = [
                KEY_A, KEY_B, KEY_C, KEY_D, KEY_E, KEY_F, KEY_G, KEY_H,
                KEY_I, KEY_J, KEY_K, KEY_L, KEY_M, KEY_N, KEY_O, KEY_P,
                KEY_Q, KEY_R, KEY_S, KEY_T, KEY_U, KEY_V, KEY_W, KEY_X,
                KEY_Y, KEY_Z, KEY_0, KEY_1, KEY_2, KEY_3, KEY_4, KEY_5,
                KEY_RIGHTALT, KEY_102ND,
                KEY_6, KEY_7, KEY_8, KEY_9, KEY_ENTER, KEY_ESC, KEY_BACKSPACE,
                KEY_TAB, KEY_SPACE, KEY_DELETE, KEY_UP, KEY_DOWN, KEY_LEFT,
                KEY_RIGHT, KEY_LEFTCTRL, KEY_LEFTALT, KEY_LEFTSHIFT, KEY_LEFTMETA,
                KEY_F1, KEY_F2, KEY_F3, KEY_F4, KEY_F5, KEY_F6, KEY_F7,
                KEY_F8, KEY_F9, KEY_F10, KEY_F11, KEY_F12, KEY_F13, KEY_F14,
                KEY_F15, KEY_MINUS, KEY_EQUAL, KEY_LEFTBRACE, KEY_RIGHTBRACE,
                KEY_SEMICOLON, KEY_APOSTROPHE, KEY_GRAVE, KEY_BACKSLASH,
                KEY_COMMA, KEY_DOT, KEY_SLASH,
            ];

            for key in all_keys {
                if libc::ioctl(fd, UI_SET_KEYBIT, key as libc::c_ulong) < 0 {
                    libc::close(fd);
                    return Err(format!("Failed to set key bit for key {key}"));
                }
            }

            // Enable mouse buttons
            let mouse_keys = [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE];
            for key in mouse_keys {
                if libc::ioctl(fd, UI_SET_KEYBIT, key as libc::c_ulong) < 0 {
                    libc::close(fd);
                    return Err(format!("Failed to set key bit for mouse button {key}"));
                }
            }

            // Enable ABS axes
            if libc::ioctl(fd, UI_SET_ABSBIT, ABS_X as libc::c_ulong) < 0 {
                libc::close(fd);
                return Err("Failed to set ABS_X bit".into());
            }
            if libc::ioctl(fd, UI_SET_ABSBIT, ABS_Y as libc::c_ulong) < 0 {
                libc::close(fd);
                return Err("Failed to set ABS_Y bit".into());
            }

            // Enable REL axes (mouse wheel)
            if libc::ioctl(fd, UI_SET_RELBIT, REL_WHEEL as libc::c_ulong) < 0 {
                libc::close(fd);
                return Err("Failed to set REL_WHEEL bit".into());
            }
            if libc::ioctl(fd, UI_SET_RELBIT, REL_HWHEEL as libc::c_ulong) < 0 {
                libc::close(fd);
                return Err("Failed to set REL_HWHEEL bit".into());
            }

            // Setup ABS limits
            let setup_abs = |code: u16| -> Result<(), String> {
                let abs_setup = UinputAbsSetup {
                    code,
                    absinfo: InputAbsinfo {
                        value: 0,
                        minimum: 0,
                        maximum: 32767,
                        fuzz: 0,
                        flat: 0,
                        resolution: 0,
                    },
                };
                if libc::ioctl(fd, UI_ABS_SETUP, &abs_setup) < 0 {
                    let err = std::io::Error::last_os_error();
                    return Err(format!("Failed to setup absolute axis {code}: {err}"));
                }
                Ok(())
            };
            setup_abs(ABS_X)?;
            setup_abs(ABS_Y)?;


            // Create device
            let mut setup: UinputSetup = std::mem::zeroed();
            let name = UINPUT_NAME.as_bytes();
            for (i, &b) in name.iter().enumerate().take(UINPUT_MAX_NAME_SIZE) {
                setup.name[i] = b;
            }
            setup.id.bustype = 0x03; // BUS_USB
            setup.id.vendor = 0x1234;
            setup.id.product = 0x5678;
            setup.id.version = 1;

            // Configure the device parameters (name + id). Required before
            // UI_DEV_CREATE on kernel >= 4.5, otherwise UI_DEV_CREATE -> EINVAL.
            if libc::ioctl(fd, UI_DEV_SETUP, &setup) < 0 {
                let err = std::io::Error::last_os_error();
                libc::close(fd);
                return Err(format!("Failed to setup uinput device: {err}"));
            }

            // Actually create the device. UI_DEV_CREATE takes no argument.
            if libc::ioctl(fd, UI_DEV_CREATE) < 0 {
                let err = std::io::Error::last_os_error();
                libc::close(fd);
                return Err(format!("Failed to create uinput device: {err}"));
            }

            // Small delay to let the device register
            std::thread::sleep(std::time::Duration::from_millis(100));

            Ok(Self { fd, last_x: 0, last_y: 0 })
        }
    }

    fn emit(&self, type_: u16, code: u16, value: i32) {
        unsafe {
            let event = InputEvent {
                time: Timeval {
                    tv_sec: 0,
                    tv_usec: 0,
                },
                type_,
                code,
                value,
            };
            libc::write(
                self.fd,
                &event as *const InputEvent as *const libc::c_void,
                std::mem::size_of::<InputEvent>(),
            );
        }
    }

    fn syn(&self) {
        self.emit(EV_SYN, SYN_REPORT, 0);
    }

    fn move_absolute(&mut self, x: i32, y: i32) {
        self.emit(EV_ABS, ABS_X, x);
        self.emit(EV_ABS, ABS_Y, y);
        self.syn();
        self.last_x = x;
        self.last_y = y;
    }

    fn move_smooth(&mut self, target_x: i32, target_y: i32, duration_ms: u64) {
        if duration_ms == 0 {
            self.move_absolute(target_x, target_y);
            return;
        }
        let steps = (duration_ms / 12) as f64;
        if steps <= 1.0 {
            self.move_absolute(target_x, target_y);
            return;
        }
        let start_x = self.last_x;
        let start_y = self.last_y;
        let steps_count = steps as u32;
        for i in 1..=steps_count {
            let t = i as f64 / steps;
            let cur_x = start_x + ((target_x - start_x) as f64 * t).round() as i32;
            let cur_y = start_y + ((target_y - start_y) as f64 * t).round() as i32;
            self.emit(EV_ABS, ABS_X, cur_x);
            self.emit(EV_ABS, ABS_Y, cur_y);
            self.syn();
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        // Final position
        self.emit(EV_ABS, ABS_X, target_x);
        self.emit(EV_ABS, ABS_Y, target_y);
        self.syn();
        self.last_x = target_x;
        self.last_y = target_y;
    }

    fn press_mouse_button(&self, button: u16) {
        self.emit(EV_KEY, button, 1);
        self.syn();
    }

    fn release_mouse_button(&self, button: u16) {
        self.emit(EV_KEY, button, 0);
        self.syn();
    }

    fn scroll(&self, clicks: i32, horizontal: bool) {
        let code = if horizontal { REL_HWHEEL } else { REL_WHEEL };
        self.emit(EV_REL, code, clicks);
        self.syn();
    }

    fn press_key(&self, keycode: u16) {
        self.emit(EV_KEY, keycode, 1); // press
        self.syn();
    }

    fn release_key(&self, keycode: u16) {
        self.emit(EV_KEY, keycode, 0); // release
        self.syn();
    }

    fn type_char(&self, c: char) -> Result<(), String> {
        if let Some((keycode, needs_shift)) = char_to_keycode(c) {
            if needs_shift {
                self.press_key(KEY_LEFTSHIFT);
            }
            self.press_key(keycode);
            self.release_key(keycode);
            if needs_shift {
                self.release_key(KEY_LEFTSHIFT);
            }
            Ok(())
        } else {
            Err(format!(
                "Character '{c}' is not supported by the virtual keyboard layout. Try using the 'paste' command instead."
            ))
        }
    }

    fn type_text(&self, text: &str) -> Result<(), String> {
        for c in text.chars() {
            self.type_char(c)?;
            // Small delay between keystrokes for reliability
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok(())
    }

    fn press_key_combo(&self, combo: &str) -> bool {
        // Parse "ctrl+s" style combos. Returns true when at least one known
        // modifier or main key matched — false means the caller should report
        // an unknown-key error instead of silently doing nothing.
        let parts: Vec<&str> = combo.split('+').collect();
        let mut modifiers: Vec<u16> = Vec::new();
        let mut main_key: Option<u16> = None;

        for part in &parts {
            let part = part.trim();
            if let Some(modifier) = modifier_to_keycode(part) {
                modifiers.push(modifier);
            } else if let Some(keycode) = keyname_to_keycode(part) {
                main_key = Some(keycode);
            }
        }

        // Press modifiers
        for &m in &modifiers {
            self.press_key(m);
        }

        if !modifiers.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(12));
        }

        // Press and release main key
        let mut recognized = !modifiers.is_empty();
        if let Some(key) = main_key {
            recognized = true;
            self.press_key(key);
            std::thread::sleep(std::time::Duration::from_millis(12));
            self.release_key(key);
        }

        if !modifiers.is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(12));
        }

        // Release modifiers in reverse order
        for &m in modifiers.iter().rev() {
            self.release_key(m);
        }

        recognized
    }
}

impl Drop for UinputDevice {
    fn drop(&mut self) {
        unsafe {
            libc::close(self.fd);
        }
    }
}

fn button_to_keycode(btn: &str) -> Option<u16> {
    match btn.to_lowercase().as_str() {
        "left" => Some(BTN_LEFT),
        "right" => Some(BTN_RIGHT),
        "middle" => Some(BTN_MIDDLE),
        _ => None,
    }
}

fn unescape_text(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => result.push('\n'),
                Some('\\') => result.push('\\'),
                Some(other) => { result.push('\\'); result.push(other); }
                None => result.push('\\'),
            }
        } else {
            result.push(c);
        }
    }
    result
}

/// Maximum length of one protocol line, excluding its `\n` delimiter.
const MAX_COMMAND_LEN: usize = 1024 * 1024;

#[derive(Debug)]
enum LineOutcome {
    /// A complete line with the `\n` (and an optional `\r` before it)
    /// removed; everything else, including leading and trailing spaces, is
    /// kept verbatim.
    Command(String),
    /// A complete line that is not valid UTF-8.
    InvalidUtf8,
    /// The line exceeded `MAX_COMMAND_LEN`. The caller reports the error and
    /// closes the connection.
    TooLong,
    /// End of stream, with or without an unterminated line: nothing to run.
    Closed,
}

/// Read one `\n`-terminated command from `reader`.
///
/// The protocol is one command per line (the client escapes newlines in text),
/// so a command can arrive split across several reads and several commands can
/// arrive in a single read. Bytes are buffered in chunks up to `MAX_COMMAND_LEN`
/// so an endless line cannot make us allocate without bound. A command whose
/// line never ends — the peer closes first — is not executed.
fn read_command_line<R: BufRead>(reader: &mut R) -> LineOutcome {
    let mut line: Vec<u8> = Vec::new();
    loop {
        let (take, done) = {
            let chunk = match reader.fill_buf() {
                Ok(chunk) => chunk,
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return LineOutcome::Closed,
            };
            if chunk.is_empty() {
                return LineOutcome::Closed;
            }
            let (content, done) = match chunk.iter().position(|&b| b == b'\n') {
                Some(pos) => (&chunk[..pos], true),
                None => (chunk, false),
            };
            if line.len() + content.len() > MAX_COMMAND_LEN {
                return LineOutcome::TooLong;
            }
            line.extend_from_slice(content);
            (content.len() + usize::from(done), done)
        };
        reader.consume(take);
        if done {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return match String::from_utf8(line) {
                Ok(cmd) => LineOutcome::Command(cmd),
                Err(_) => LineOutcome::InvalidUtf8,
            };
        }
    }
}

/// Run the line protocol over `reader`/`writer`: read one command, hand it to
/// `execute`, and write back its single-line response.
fn serve_commands<R: BufRead, W: Write, F: FnMut(&str) -> String>(
    reader: &mut R,
    writer: &mut W,
    mut execute: F,
) {
    loop {
        let response = match read_command_line(reader) {
            LineOutcome::Command(cmd) => execute(&cmd),
            LineOutcome::InvalidUtf8 => "ERR:invalid UTF-8".to_string(),
            LineOutcome::TooLong => {
                let _ = writer.write_all(b"ERR:command too long\n");
                return;
            }
            LineOutcome::Closed => return,
        };
        if writer.write_all(format!("{response}\n").as_bytes()).is_err() {
            return;
        }
    }
}

fn execute_command(msg: &str, dev: &mut UinputDevice) -> String {
    match msg {
        "PING" => "OK".to_string(),
        "VERSION" => format!("OK:{PROTOCOL_VERSION}"),
        text if text.starts_with("TYPE:") => {
            let raw = &text[5..];
            // Client escapes \n→\\n and \\→\\\\ before sending.
            let text = unescape_text(raw);
            match dev.type_text(&text) {
                Ok(()) => "OK".to_string(),
                Err(e) => format!("ERR:{e}"),
            }
        }
        key if key.starts_with("KEY:") => {
            let key = &key[4..];
            if dev.press_key_combo(key) {
                "OK".to_string()
            } else {
                format!("ERR:unknown key:{key}")
            }
        }
        move_cmd if move_cmd.starts_with("MOVE:") => {
            let parts: Vec<&str> = move_cmd[5..].split(':').collect();
            if parts.len() == 2 {
                if let (Ok(x), Ok(y)) = (parts[0].parse::<i32>(), parts[1].parse::<i32>()) {
                    dev.move_absolute(x, y);
                    "OK".to_string()
                } else {
                    "ERR:invalid coordinates".to_string()
                }
            } else {
                "ERR:invalid move command format".to_string()
            }
        }
        smooth_cmd if smooth_cmd.starts_with("MOVE_SMOOTH:") => {
            let parts: Vec<&str> = smooth_cmd[12..].split(':').collect();
            if parts.len() == 3 {
                if let (Ok(x), Ok(y), Ok(duration)) = (parts[0].parse::<i32>(), parts[1].parse::<i32>(), parts[2].parse::<u64>()) {
                    dev.move_smooth(x, y, duration);
                    "OK".to_string()
                } else {
                    "ERR:invalid parameters".to_string()
                }
            } else {
                "ERR:invalid move_smooth command format".to_string()
            }
        }
        click_cmd if click_cmd.starts_with("CLICK:") => {
            let button_name = &click_cmd[6..];
            if let Some(code) = button_to_keycode(button_name) {
                dev.press_mouse_button(code);
                std::thread::sleep(std::time::Duration::from_millis(50));
                dev.release_mouse_button(code);
                "OK".to_string()
            } else {
                format!("ERR:unknown mouse button:{button_name}")
            }
        }
        down_cmd if down_cmd.starts_with("MOUSE_DOWN:") => {
            let button_name = &down_cmd[11..];
            if let Some(code) = button_to_keycode(button_name) {
                dev.press_mouse_button(code);
                "OK".to_string()
            } else {
                format!("ERR:unknown mouse button:{button_name}")
            }
        }
        up_cmd if up_cmd.starts_with("MOUSE_UP:") => {
            let button_name = &up_cmd[9..];
            if let Some(code) = button_to_keycode(button_name) {
                dev.release_mouse_button(code);
                "OK".to_string()
            } else {
                format!("ERR:unknown mouse button:{button_name}")
            }
        }
        scroll_cmd if scroll_cmd.starts_with("SCROLL:") => {
            let parts: Vec<&str> = scroll_cmd[7..].split(':').collect();
            if parts.len() == 2 {
                if let (Ok(clicks), Ok(horizontal)) = (parts[0].parse::<i32>(), parts[1].parse::<bool>()) {
                    dev.scroll(clicks, horizontal);
                    "OK".to_string()
                } else {
                    "ERR:invalid scroll parameters".to_string()
                }
            } else {
                "ERR:invalid scroll command format".to_string()
            }
        }
        _ => format!("ERR:unknown command:{msg}"),
    }
}

fn handle_client(stream: UnixStream, device: Arc<Mutex<UinputDevice>>) {
    std::thread::spawn(move || {
        let Ok(read_stream) = stream.try_clone() else {
            return;
        };
        let mut reader = BufReader::new(read_stream);
        let mut writer = stream;
        serve_commands(&mut reader, &mut writer, |msg| {
            let mut dev = device.lock().unwrap();
            execute_command(msg, &mut dev)
        });
    });
}

/// Uid the socket should belong to when started under sudo: the user who ran
/// sudo (SUDO_UID), never root. `None` when not root or SUDO_UID is absent or
/// not a valid non-root uid.
fn sudo_owner_uid() -> Option<u32> {
    if unsafe { libc::geteuid() } != 0 {
        return None;
    }
    let raw = std::env::var("SUDO_UID").ok()?;
    parse_sudo_uid(&raw)
}

fn parse_sudo_uid(raw: &str) -> Option<u32> {
    match raw.trim().parse::<u32>() {
        Ok(uid) if uid != 0 => Some(uid),
        _ => None,
    }
}

fn chown_socket(path: &std::path::Path, uid: u32) -> std::io::Result<()> {
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "socket path contains a NUL byte",
        )
    })?;
    let rc = unsafe { libc::chown(c_path.as_ptr(), uid, u32::MAX) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub fn main() {
    let args: Vec<String> = std::env::args().collect();

    // Parse --foreground flag
    let _foreground = args.iter().any(|a| a == "--foreground" || a == "-f");

    eprintln!("mk-daemon: starting...");

    // Check if running as root
    unsafe {
        if libc::getuid() != 0 {
            eprintln!("mk-daemon: WARNING - not running as root, uinput may fail");
        }
    }

    let socket_path = daemon::daemon_socket_path();

    // A stale socket left by a dead daemon is removed; a live daemon, or
    // anything that is not a socket, stops the start instead of being
    // replaced.
    if let Err(e) = daemon::prepare_socket_path(&socket_path) {
        eprintln!("mk-daemon: {e}");
        std::process::exit(1);
    }

    // An older version bound its socket in /tmp: remove that leftover if it
    // is stale. Never a reason to stop: anyone can listen on a path in /tmp,
    // and refusing to start would hand every local user an off switch.
    if let Err(e) = daemon::clean_legacy_socket() {
        eprintln!("mk-daemon: WARNING - {e}. This version does not use it; if it is an old mk-daemon, stop it");
    }

    // Create uinput device
    let device = match UinputDevice::create() {
        Ok(d) => {
            eprintln!("mk-daemon: virtual keyboard created: {}", UINPUT_NAME);
            Arc::new(Mutex::new(d))
        }
        Err(e) => {
            eprintln!("mk-daemon: failed to create uinput device: {e}");
            eprintln!("mk-daemon: make sure /dev/uinput is accessible");
            std::process::exit(1);
        }
    };

    // Create socket. It is born with mode 0600: the umask is narrowed around
    // the bind, so there is no window where it is looser.
    let listener = match daemon::bind_private_socket(&socket_path) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("mk-daemon: {e}");
            std::process::exit(1);
        }
    };
    eprintln!("mk-daemon: listening on {}", socket_path.display());

    // Under sudo the socket belongs to the user who invoked sudo, not to
    // root, or that user could not connect to their own daemon.
    if let Some(uid) = sudo_owner_uid()
        && let Err(e) = chown_socket(&socket_path, uid)
    {
        eprintln!(
            "mk-daemon: failed to hand socket {} to uid {uid}: {e}",
            socket_path.display()
        );
        let _ = fs::remove_file(&socket_path);
        std::process::exit(1);
    }

    // Set socket to non-blocking for clean shutdown
    listener.set_nonblocking(true).ok();

    eprintln!("mk-daemon: ready. Press Ctrl+C to stop.");

    // Handle Ctrl+C
    static STOPPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    extern "C" fn signal_handler(_: libc::c_int) {
        STOPPING.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    unsafe {
        libc::signal(libc::SIGINT, signal_handler as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, signal_handler as *const () as libc::sighandler_t);
    }

    loop {
        if STOPPING.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }

        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).ok();
                handle_client(stream, device.clone());
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(100));
                continue;
            }
            Err(_) => {
                std::thread::sleep(std::time::Duration::from_millis(100));
                continue;
            }
        }
    }

    eprintln!("mk-daemon: shutting down...");
    let _ = fs::remove_file(&socket_path);
    eprintln!("mk-daemon: stopped.");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufReader, Cursor, Read as _};

    fn read_response_line(reader: &mut impl BufRead) -> String {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        line
    }

    /// Start `serve_commands` on a socketpair, recording every command it sees.
    fn pair_server() -> (UnixStream, std::thread::JoinHandle<Vec<String>>) {
        let (client, server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            let mut reader = BufReader::new(server.try_clone().unwrap());
            let mut writer = server;
            let recorder = Arc::new(Mutex::new(Vec::<String>::new()));
            let sink = recorder.clone();
            serve_commands(&mut reader, &mut writer, |cmd| {
                sink.lock().unwrap().push(cmd.to_string());
                "OK".to_string()
            });
            recorder.lock().unwrap().clone()
        });
        (client, handle)
    }

    #[test]
    fn long_command_split_in_small_chunks_arrives_whole() {
        let (client, handle) = pair_server();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        let mut writer = client;
        let text: String = std::iter::repeat_n("añ", 50_000).collect();
        assert_eq!(text.chars().count(), 100_000);

        let payload = format!("TYPE:{text}\n");
        for chunk in payload.as_bytes().chunks(7) {
            writer.write_all(chunk).unwrap();
        }

        assert_eq!(read_response_line(&mut reader), "OK\n");
        drop(writer);
        drop(reader);
        assert_eq!(handle.join().unwrap(), vec![format!("TYPE:{text}")]);
    }

    #[test]
    fn two_commands_in_one_write_are_two_commands() {
        let (client, handle) = pair_server();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        let mut writer = client;

        writer.write_all(b"PING\nVERSION\n").unwrap();

        assert_eq!(read_response_line(&mut reader), "OK\n");
        assert_eq!(read_response_line(&mut reader), "OK\n");
        drop(writer);
        drop(reader);
        assert_eq!(handle.join().unwrap(), vec!["PING", "VERSION"]);
    }

    #[test]
    fn invalid_utf8_is_reported_and_next_command_still_works() {
        let (client, handle) = pair_server();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        let mut writer = client;

        writer.write_all(b"TYPE:\xff\xfe\nPING\n").unwrap();

        assert_eq!(read_response_line(&mut reader), "ERR:invalid UTF-8\n");
        assert_eq!(read_response_line(&mut reader), "OK\n");
        drop(writer);
        drop(reader);
        assert_eq!(handle.join().unwrap(), vec!["PING"]);
    }

    #[test]
    fn command_over_the_limit_is_rejected_and_closes_the_connection() {
        let (client, handle) = pair_server();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        let mut writer = client;

        // The server stops reading once the cap is crossed, so the tail of
        // this write may fail with a broken pipe; that is expected.
        let big = vec![b'a'; MAX_COMMAND_LEN + 16];
        let _ = writer.write_all(&big);

        assert_eq!(read_response_line(&mut reader), "ERR:command too long\n");

        let mut rest = Vec::new();
        reader.read_to_end(&mut rest).unwrap();
        assert!(rest.is_empty(), "daemon should have closed the connection");
        drop(writer);
        assert!(handle.join().unwrap().is_empty());
    }

    #[test]
    fn unterminated_command_is_not_executed_when_the_connection_closes() {
        let mut seen = Vec::new();
        let mut out: Vec<u8> = Vec::new();
        serve_commands(
            &mut Cursor::new(b"PING".to_vec()),
            &mut out,
            |cmd| {
                seen.push(cmd.to_string());
                "OK".to_string()
            },
        );
        assert!(seen.is_empty());
        assert!(out.is_empty());

        let (client, handle) = pair_server();
        let mut writer = client;
        writer.write_all(b"PING").unwrap();
        drop(writer);
        assert!(handle.join().unwrap().is_empty());
    }

    #[test]
    fn spaces_are_preserved_and_only_the_line_delimiter_is_removed() {
        let (client, handle) = pair_server();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        let mut writer = client;

        writer
            .write_all(b"  TYPE:  hola  \r\nTYPE: x \nPING\r\n")
            .unwrap();

        for _ in 0..3 {
            assert_eq!(read_response_line(&mut reader), "OK\n");
        }
        drop(writer);
        drop(reader);
        assert_eq!(
            handle.join().unwrap(),
            vec!["  TYPE:  hola  ", "TYPE: x ", "PING"]
        );
    }

    #[test]
    fn sudo_uid_must_be_a_non_root_uid() {
        assert_eq!(parse_sudo_uid("1000"), Some(1000));
        assert_eq!(parse_sudo_uid(" 1000\n"), Some(1000));
        assert_eq!(parse_sudo_uid("0"), None);
        assert_eq!(parse_sudo_uid(""), None);
        assert_eq!(parse_sudo_uid("-1"), None);
        assert_eq!(parse_sudo_uid("root"), None);
        assert_eq!(parse_sudo_uid("99999999999999999999"), None);
    }

    #[test]
    fn read_command_line_keeps_edges_and_accepts_exactly_the_limit() {
        let mut cursor = Cursor::new(b"  hi  \r\n".to_vec());
        assert!(matches!(
            read_command_line(&mut cursor),
            LineOutcome::Command(cmd) if cmd == "  hi  "
        ));

        let exact = vec![b'a'; MAX_COMMAND_LEN];
        let mut line = exact.clone();
        line.push(b'\n');
        let mut cursor = Cursor::new(line);
        assert!(matches!(
            read_command_line(&mut cursor),
            LineOutcome::Command(cmd) if cmd.len() == MAX_COMMAND_LEN
        ));
    }
}
