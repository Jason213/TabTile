//! macOS 应用功能键。规则只匹配一个完整的应用标识，选中的物理键先恢复为标准 F 键，
//! 再按修饰键精确查找输出；没有对应组合时保留原修饰键。
use crate::shortcut::{Key, Mods, Shortcut};

pub const ROW: [Key; 12] = [
    Key::F1,
    Key::F2,
    Key::F3,
    Key::F4,
    Key::F5,
    Key::F6,
    Key::F7,
    Key::F8,
    Key::F9,
    Key::F10,
    Key::F11,
    Key::F12,
];

/// F13–F20 仅作输出，不扩展全局布局快捷键的键集。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Output {
    Shortcut(Shortcut),
    Extended(Mods, u8),
}

impl Output {
    /// 解析录入或手填的目标键。空字符串表示沿用输入，由规则处理。
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if let Ok(sc) = s.parse() {
            return Some(Self::Shortcut(sc));
        }
        let (mods, last) = match s.rsplit_once('+') {
            None => (Mods::default(), s),
            Some(("", _)) => return None,
            Some((prefix, key)) => (crate::drag::parse_mods(prefix).ok()?, key),
        };
        let n = last.trim().strip_prefix(['f', 'F'])?.parse().ok()?;
        (13..=20).contains(&n).then_some(Self::Extended(mods, n))
    }
}

impl std::fmt::Display for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shortcut(sc) => write!(f, "{sc}"),
            Self::Extended(mods, n) => {
                if *mods != Mods::default() {
                    write!(f, "{}+", crate::drag::mods_text(*mods))?;
                }
                write!(f, "f{n}")
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Rule {
    pub app: String,
    pub from: Shortcut,
    pub to: Output,
}

impl Rule {
    /// 空目标表示把原组合直接交给应用。拒绝空应用、通配符及非功能键输入。
    pub fn new(app: &str, from: &str, to: &str) -> Option<Self> {
        let app = app.trim();
        let from = from.parse::<Shortcut>().ok()?;
        if app.is_empty()
            || app.contains(['*', '?'])
            || app.chars().any(char::is_control)
            || !ROW.contains(&from.key)
        {
            return None;
        }
        let to = if to.trim().is_empty() {
            Output::Shortcut(from)
        } else {
            Output::parse(to)?
        };
        Some(Self {
            app: app.into(),
            from,
            to,
        })
    }

    pub fn same_input(&self, other: &Self) -> bool {
        self.app.eq_ignore_ascii_case(&other.app) && self.from == other.from
    }

    pub fn standard(&self) -> bool {
        self.to == Output::Shortcut(self.from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_migration_and_duplicate_rules() {
        use crate::config::{parse, to_json_string};
        assert!(parse("{}").config.function_keys.is_empty());
        let r = parse(
            r#"{"function_keys":[
            {"app":"org.example.A","from":"F7"},
            {"app":"org.example.a","from":"f7","to":"f16"},
            {"app":"org.example.B","from":"shift+F4","to":"shift+f16"},
            {"app":"org.example.C","from":"f4","to":null} ]}"#,
        );
        assert_eq!(r.warnings.len(), 2);
        let saved = r.config;
        assert_eq!(saved.function_keys.len(), 2);
        assert!(saved.function_keys[0].standard());
        assert_eq!(parse(&to_json_string(&saved)).config, saved);
    }

    #[test]
    fn exact_app_and_modifiers() {
        let bare = Rule::new("org.example.One", "F7", "").unwrap();
        assert!(bare.standard());
        assert!(
            bare.same_input(&Rule::new("ORG.example.One", "f7", "ctrl+alt+shift+down").unwrap())
        );
        assert!(
            !bare.same_input(
                &Rule::new("org.example.One", "shift+f7", "ctrl+alt+shift+up").unwrap()
            )
        );
        assert!(!bare.same_input(&Rule::new("org.example.One.helper", "f7", "").unwrap()));
        for k in ROW {
            assert!(Rule::new("app", k.name(), "").unwrap().standard());
        }
    }

    #[test]
    fn output_roundtrips_and_invalid_input_is_rejected() {
        assert_eq!(Output::parse("  Shift+F17 "), Output::parse("shift+f17"));
        for dst in [
            "f16",
            "shift+f16",
            "f17",
            "cmd+shift+right_bracket",
            "ctrl+alt+shift+down",
            "f20",
        ] {
            let output = Rule::new("app", "f4", dst).unwrap().to;
            assert_eq!(Output::parse(&output.to_string()), Some(output));
        }
        for s in ["f0", "f13", "a", "shift+shift+f4", "ctrl+", "f4+f5"] {
            assert!(Rule::new("app", s, "").is_none());
        }
        for s in ["+f16", "f21", "a+f16", "cmd+cmd+f16", "shell:echo"] {
            assert!(Rule::new("app", "f4", s).is_none());
        }
        assert!(Rule::new("*", "f7", "").is_none());
        assert!(Rule::new(" ", "f7", "").is_none());
    }
}
