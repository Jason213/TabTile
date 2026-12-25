//! 物理键到 Carbon 虚拟键码（kVK_*，按键位而非字符）以及修饰键位的映射。

use tabtile_core::function_keys::ROW;
use tabtile_core::shortcut::{Key, Mods};

/// 物理键对应的 Carbon 虚拟键码；不支持的键返回 `None`。
pub fn carbon_keycode(key: Key) -> Option<u32> {
    use Key::*;
    #[rustfmt::skip]
    let code = match key {
        A => 0x00, S => 0x01, D => 0x02, F => 0x03, H => 0x04, G => 0x05, Z => 0x06, X => 0x07, C => 0x08, V => 0x09,
        B => 0x0B, Q => 0x0C, W => 0x0D, E => 0x0E, R => 0x0F, Y => 0x10, T => 0x11, O => 0x1F, U => 0x20, I => 0x22,
        P => 0x23, L => 0x25, J => 0x26, K => 0x28, N => 0x2D, M => 0x2E,
        Digit1 => 0x12, Digit2 => 0x13, Digit3 => 0x14, Digit4 => 0x15, Digit6 => 0x16, Digit5 => 0x17, Digit9 => 0x19,
        Digit7 => 0x1A, Digit8 => 0x1C, Digit0 => 0x1D,
        Equal => 0x18, Minus => 0x1B, RightBracket => 0x1E, LeftBracket => 0x21, Quote => 0x27, Semicolon => 0x29,
        Backslash => 0x2A, Comma => 0x2B, Slash => 0x2C, Period => 0x2F, Grave => 0x32,
        Enter => 0x24, Tab => 0x30, Space => 0x31, Backspace => 0x33, Escape => 0x35, Delete => 0x75,
        Home => 0x73, PageUp => 0x74, End => 0x77, PageDown => 0x79,
        Left => 0x7B, Right => 0x7C, Down => 0x7D, Up => 0x7E,
        F1 => 0x7A, F2 => 0x78, F3 => 0x63, F4 => 0x76, F5 => 0x60, F6 => 0x61, F7 => 0x62, F8 => 0x64, F9 => 0x65,
        F10 => 0x6D, F11 => 0x67, F12 => 0x6F,
    };
    Some(code)
}

/// Carbon 虚拟键码对应的物理键；不在键码表里的返回 `None`。
pub fn key_for_carbon(code: u32) -> Option<Key> {
    Key::ALL
        .iter()
        .copied()
        .find(|k| carbon_keycode(*k) == Some(code))
}

const F13_TO_F20: [u32; 8] = [0x69, 0x6B, 0x71, 0x6A, 0x40, 0x4F, 0x50, 0x5A];

pub(super) fn extended_function_code(n: u8) -> Option<u32> {
    F13_TO_F20.get(usize::from(n.checked_sub(13)?)).copied()
}

pub(super) fn extended_function_number(code: u32) -> Option<u8> {
    F13_TO_F20
        .iter()
        .position(|&key| key == code)
        .map(|i| i as u8 + 13)
}

pub(super) fn top_row_key(code: u32) -> Option<Key> {
    ROW.into_iter().find(|&k| carbon_keycode(k) == Some(code))
}

/// Carbon 虚拟键码是否为功能键 F1–F20（会话中按它放行给其他应用的全局快捷键）。
pub fn is_function_key(code: u32) -> bool {
    top_row_key(code).is_some() || F13_TO_F20.contains(&code)
}

/// 修饰键组合对应的 Carbon 修饰键位：⌘ 0x100、⇧ 0x200、⌥ 0x800、⌃ 0x1000。
pub fn carbon_mods(m: Mods) -> u32 {
    [
        (m.cmd, 0x100),
        (m.shift, 0x200),
        (m.alt, 0x800),
        (m.ctrl, 0x1000),
    ]
    .into_iter()
    .filter(|(on, _)| *on)
    .map(|(_, bit)| bit)
    .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tabtile_core::shortcut::{Key, Mods};

    #[test]
    fn keycodes() {
        let k = |key| carbon_keycode(key).unwrap();
        assert_eq!(k(Key::Left), 0x7B);
        assert_eq!(k(Key::Right), 0x7C);
        assert_eq!(k(Key::Down), 0x7D);
        assert_eq!(k(Key::Up), 0x7E);
        assert_eq!(k(Key::A), 0x00);
        assert_eq!(k(Key::D), 0x02);
        assert_eq!(k(Key::Enter), 0x24);
        assert_eq!(k(Key::Backspace), 0x33);
        assert_eq!(k(Key::Equal), 0x18);
        assert_eq!(k(Key::Minus), 0x1B);
        assert!(Key::ALL.iter().all(|&key| carbon_keycode(key).is_some()));
    }

    /// F1–F20 是功能键；字母、数字、方向键不是。
    #[test]
    fn function_keys() {
        for &key in Key::ALL.iter() {
            let code = carbon_keycode(key).unwrap();
            assert_eq!(top_row_key(code), ROW.contains(&key).then_some(key));
            assert_eq!(is_function_key(code), ROW.contains(&key));
        }
        for n in 13..=20 {
            assert_eq!(top_row_key(extended_function_code(n).unwrap()), None);
            assert_eq!(
                extended_function_number(extended_function_code(n).unwrap()),
                Some(n)
            );
        }
        assert_eq!(extended_function_number(0x76), None);
        for code in [0x7A, 0x6F, 0x69, 0x6B, 0x71, 0x6A, 0x40, 0x4F, 0x50, 0x5A] {
            assert!(is_function_key(code), "{code:#x}");
        }
        for code in [0x00, 0x15, 0x7B, 0x31, 0x24] {
            assert!(!is_function_key(code), "{code:#x}");
        }
    }

    #[test]
    fn mods() {
        let ca = Mods {
            ctrl: true,
            alt: true,
            ..Default::default()
        };
        assert_eq!(carbon_mods(ca), 0x1800);
        assert_eq!(carbon_mods(Mods { cmd: true, ..ca }), 0x1900);
    }
}
