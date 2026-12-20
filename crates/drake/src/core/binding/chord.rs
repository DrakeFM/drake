#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Keysym(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Mods(u8);

impl Mods {
    pub const NONE: Mods = Mods(0);
    pub const CTRL: Mods = Mods(1);
    pub const SHIFT: Mods = Mods(2);
    pub const ALT: Mods = Mods(4);
    pub const SUPER: Mods = Mods(8);

    #[must_use]
    pub const fn union(self, other: Mods) -> Mods {
        Mods(self.0 | other.0)
    }

    pub const fn contains(self, other: Mods) -> bool {
        self.0 & other.0 == other.0
    }

    #[must_use]
    pub const fn without(self, other: Mods) -> Mods {
        Mods(self.0 & !other.0)
    }

    pub const fn count(self) -> u32 {
        self.0.count_ones()
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Chord {
    pub key: Keysym,
    pub mods: Mods,
}

impl Chord {
    pub const fn new(key: Keysym, mods: Mods) -> Chord {
        Chord { key, mods }
    }
}

pub trait KeyNames {
    fn keysym(&self, name: &str) -> Option<Keysym>;
}

pub(crate) fn key(name: &str, names: &dyn KeyNames) -> Option<Keysym> {
    names
        .keysym(name)
        .or_else(|| names.keysym(&name.to_ascii_lowercase()))
}

pub fn parse(text: &str, names: &dyn KeyNames) -> Option<Chord> {
    let mut parts: Vec<&str> = text.split('+').map(str::trim).collect();
    let name = parts.pop().filter(|n| !n.is_empty())?;
    let mut mods = Mods::NONE;
    for m in parts {
        mods = mods.union(match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Mods::CTRL,
            "shift" => Mods::SHIFT,
            "alt" => Mods::ALT,
            "super" => Mods::SUPER,
            _ => return None,
        });
    }
    Some(Chord {
        key: key(name, names)?,
        mods,
    })
}

#[cfg(test)]
pub(crate) struct TestNames;

#[cfg(test)]
impl KeyNames for TestNames {
    fn keysym(&self, name: &str) -> Option<Keysym> {
        const TABLE: &[(&str, u32)] = &[
            ("space", 0x20),
            ("Escape", 0xff1b),
            ("Return", 0xff0d),
            ("KP_Enter", 0xff8d),
            ("Tab", 0xff09),
            ("ISO_Left_Tab", 0xfe20),
            ("BackSpace", 0xff08),
            ("Delete", 0xffff),
            ("Home", 0xff50),
            ("Left", 0xff51),
            ("Up", 0xff52),
            ("Right", 0xff53),
            ("Down", 0xff54),
            ("Page_Up", 0xff55),
            ("Page_Down", 0xff56),
            ("End", 0xff57),
            ("Menu", 0xff67),
            ("F1", 0xffbe),
            ("F2", 0xffbf),
            ("F3", 0xffc0),
            ("F4", 0xffc1),
            ("F5", 0xffc2),
            ("F6", 0xffc3),
            ("F9", 0xffc6),
            ("F10", 0xffc7),
            ("Insert", 0xff63),
            ("slash", 0x2f),
            ("backslash", 0x5c),
            ("period", 0x2e),
            ("semicolon", 0x3b),
            ("ISO_Enter", 0xfe34),
            ("KP_Space", 0xff80),
        ];
        if let [c] = name.as_bytes() {
            if c.is_ascii_alphanumeric() {
                return Some(Keysym(u32::from(c.to_ascii_lowercase())));
            }
        }
        let k = TABLE.iter().find(|(n, _)| *n == name).map(|(_, k)| *k)?;
        Some(Keysym(if k == 0xfe20 { 0xff09 } else { k }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chords_parse_case_and_modifier_order_free() {
        let n = &TestNames;
        let a = parse("Ctrl+Shift+Z", n).unwrap();
        assert_eq!(a, parse("shift+ctrl+z", n).unwrap());
        assert_eq!(a.mods, Mods::CTRL.union(Mods::SHIFT));
        assert_eq!(
            parse("ISO_Left_Tab", n).unwrap().key,
            parse("Tab", n).unwrap().key
        );
        assert!(parse("Hyper+X", n).is_none());
        assert!(parse("Ctrl+", n).is_none());
        assert!(parse("NoSuchKey", n).is_none());
    }
}
