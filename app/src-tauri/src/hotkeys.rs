//! Global hotkeys that also work while a game has focus.
//!
//! Games often read the keyboard through Raw Input with `RIDEV_NOHOTKEYS`, and then Windows
//! never delivers hotkeys made with `RegisterHotKey` (what tauri-plugin-global-shortcut uses)
//! while the game has focus. So on Windows a thread polls the key state instead, as OBS does.
//! The keys still reach the focused program too.

/// A key with the modifiers that must be held, and no others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Combo {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    /// A Windows virtual-key code.
    pub vk: u16,
}

/// Parses "Ctrl+Alt+B", "Shift+F9", "Ctrl+Numpad5" and the like, case-insensitively.
pub fn parse(text: &str) -> Result<Combo, String> {
    let mut combo = Combo {
        ctrl: false,
        alt: false,
        shift: false,
        win: false,
        vk: 0,
    };
    for part in text.split('+').map(str::trim) {
        if part.is_empty() {
            return Err(format!("{text:?} has an empty part; write it like Ctrl+Alt+B."));
        }
        let lower = part.to_ascii_lowercase();
        match lower.as_str() {
            "ctrl" | "control" | "cmdorctrl" | "cmdorcontrol" | "commandorcontrol" | "commandorctrl" => {
                combo.ctrl = true
            }
            "alt" | "option" => combo.alt = true,
            "shift" => combo.shift = true,
            "win" | "windows" | "super" | "meta" | "cmd" | "command" => combo.win = true,
            _ => {
                if combo.vk != 0 {
                    return Err(format!("{text:?} names two keys; use one key with modifiers."));
                }
                combo.vk = key_code(&lower).ok_or_else(|| {
                    format!(
                        "Unknown key {part:?} in {text:?}. Use A-Z, 0-9, F1-F24, Numpad0-9, Space, \
                         Enter, Tab, Insert, Delete, Home, End, PageUp, PageDown, arrows, Pause, \
                         ScrollLock or PrintScreen."
                    )
                })?;
            }
        }
    }
    if combo.vk == 0 {
        return Err(format!("{text:?} has no key, only modifiers."));
    }
    Ok(combo)
}

fn key_code(name: &str) -> Option<u16> {
    let name = name
        .strip_prefix("key")
        .filter(|rest| rest.len() == 1)
        .or_else(|| name.strip_prefix("digit").filter(|rest| rest.len() == 1))
        .unwrap_or(name);
    let bytes = name.as_bytes();
    if bytes.len() == 1 {
        let c = bytes[0];
        return match c {
            b'a'..=b'z' => Some(u16::from(c - b'a' + b'A')),
            b'0'..=b'9' => Some(u16::from(c)),
            _ => None,
        };
    }
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u16>().ok()) {
        return (1..=24).contains(&n).then(|| 0x6F + n);
    }
    if let Some(n) = name.strip_prefix("numpad").and_then(|n| n.parse::<u16>().ok()) {
        return (n <= 9).then(|| 0x60 + n);
    }
    Some(match name {
        "space" => 0x20,
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "escape" | "esc" => 0x1B,
        "backspace" => 0x08,
        "insert" | "ins" => 0x2D,
        "delete" | "del" => 0x2E,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "up" | "arrowup" => 0x26,
        "down" | "arrowdown" => 0x28,
        "left" | "arrowleft" => 0x25,
        "right" | "arrowright" => 0x27,
        "pause" => 0x13,
        "scrolllock" => 0x91,
        "printscreen" | "print" => 0x2C,
        "numpadadd" | "numadd" => 0x6B,
        "numpadsubtract" | "numsub" => 0x6D,
        "numpadmultiply" | "nummult" => 0x6A,
        "numpaddivide" | "numdiv" => 0x6F,
        "numpaddecimal" | "numdec" => 0x6E,
        _ => return None,
    })
}

#[cfg(windows)]
pub use poll::Poller;

#[cfg(windows)]
mod poll {
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        thread,
        time::Duration,
    };

    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

    use super::Combo;

    const VK_SHIFT: u16 = 0x10;
    const VK_CONTROL: u16 = 0x11;
    const VK_MENU: u16 = 0x12;
    const VK_LWIN: u16 = 0x5B;
    const VK_RWIN: u16 = 0x5C;

    fn down(vk: u16) -> bool {
        // SAFETY: GetAsyncKeyState only reads the keyboard state.
        (unsafe { GetAsyncKeyState(i32::from(vk)) } as u16) & 0x8000 != 0
    }

    fn held(combo: &Combo) -> bool {
        down(combo.vk)
            && down(VK_CONTROL) == combo.ctrl
            && down(VK_MENU) == combo.alt
            && down(VK_SHIFT) == combo.shift
            && (down(VK_LWIN) || down(VK_RWIN)) == combo.win
    }

    /// Polls the bindings every 10 ms and calls `fire` once per press. Stops when dropped.
    pub struct Poller {
        stop: Arc<AtomicBool>,
    }

    impl Poller {
        pub fn start<T: Copy + Send + 'static>(
            bindings: Vec<(Combo, T)>,
            fire: impl Fn(T) + Send + 'static,
        ) -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let stopped = Arc::clone(&stop);
            thread::Builder::new()
                .name("hotkeys".into())
                .spawn(move || {
                    let mut was = vec![false; bindings.len()];
                    while !stopped.load(Ordering::Relaxed) {
                        for (i, (combo, action)) in bindings.iter().enumerate() {
                            let now = held(combo);
                            if now && !was[i] {
                                fire(*action);
                            }
                            was[i] = now;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                })
                .expect("couldn't start the hotkey thread");
            Self { stop }
        }
    }

    impl Drop for Poller {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_hotkeys() {
        let c = parse("Ctrl+Alt+B").unwrap();
        assert!(c.ctrl && c.alt && !c.shift && !c.win);
        assert_eq!(c.vk, 0x42);
        assert_eq!(parse("shift + f9").unwrap().vk, 0x78);
        assert_eq!(parse("CmdOrControl+KeyS").unwrap(), Combo { ctrl: true, alt: false, shift: false, win: false, vk: 0x53 });
        assert_eq!(parse("Ctrl+Numpad5").unwrap().vk, 0x65);
        assert_eq!(parse("Alt+Digit1").unwrap().vk, 0x31);
        assert_eq!(parse("Pause").unwrap().vk, 0x13);
    }

    #[test]
    fn rejects_bad_hotkeys() {
        assert!(parse("Ctrl+Alt").unwrap_err().contains("no key"));
        assert!(parse("Ctrl+A+B").unwrap_err().contains("two keys"));
        assert!(parse("Ctrl+Foo").unwrap_err().contains("Unknown key"));
        assert!(parse("Ctrl++B").unwrap_err().contains("empty part"));
        assert!(parse("F25").is_err());
    }
}
