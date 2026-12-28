use serde_json::{Value, json};

use super::*;
use crate::testing::{FakePc, Random};

pub(crate) struct TestKey(pub String);

impl TestKey {
    pub fn new() -> Self {
        let name = tempfile::Builder::new().rand_bytes(12).tempfile().unwrap();
        let name = name.path().file_name().unwrap().to_string_lossy();
        Self(format!("Software\\nix-win-test-{}", &name[4..]))
    }

    fn pc(&self) -> Pc {
        Pc {
            registry: Box::new(LiveRegistry::below(&self.0)),
            ..FakePc::default().pc()
        }
    }
}

impl Drop for TestKey {
    fn drop(&mut self) {
        use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteTreeW};
        use windows::core::HSTRING;
        assert!(self.0.starts_with("Software\\nix-win-test-"));
        for link in ["Link", "Policies\\Link"] {
            links::delete(&format!("{}\\HKCU\\Software\\{link}", self.0));
        }
        // SAFETY: the string outlives the call, which deletes only the test key.
        unsafe {
            let _ = RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(self.0.as_str()));
        }
    }
}

pub(crate) mod links {
    use windows::Wdk::System::Registry::NtDeleteKey;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_LINK, REG_OPTION_CREATE_LINK,
        REG_OPTION_OPEN_LINK, RegCloseKey, RegCreateKeyExW, RegOpenKeyExW, RegSetValueExW,
    };
    use windows::core::{HSTRING, PCWSTR, w};

    /// Make `path` a registry link to `target`, both below HKCU.
    pub fn create(path: &str, target: &str) {
        let sid = crate::win::own_sid().unwrap();
        let target =
            super::value::wide_bytes(format!("\\REGISTRY\\USER\\{sid}\\{target}").encode_utf16());
        let mut key = HKEY::default();
        // SAFETY: the strings and `key` outlive the calls.
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                None,
                PCWSTR::null(),
                REG_OPTION_CREATE_LINK,
                KEY_ALL_ACCESS,
                None,
                &mut key,
                None,
            )
            .ok()
            .unwrap();
            let set = RegSetValueExW(key, w!("SymbolicLinkValue"), None, REG_LINK, Some(&target));
            let _ = RegCloseKey(key);
            set.ok().unwrap();
        }
    }

    pub fn delete(path: &str) {
        let mut key = HKEY::default();
        // SAFETY: the link itself is opened and deleted, not what it leads to.
        unsafe {
            let opened = RegOpenKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(path),
                Some(REG_OPTION_OPEN_LINK.0),
                KEY_ALL_ACCESS,
                &mut key,
            );
            if opened.is_ok() {
                let _ = NtDeleteKey(HANDLE(key.0));
                let _ = RegCloseKey(key);
            }
        }
    }
}

fn value(key: &str, name: &str, data: Data) -> RegistryValue {
    RegistryValue::new(key, name, data).unwrap()
}

fn random_data(random: &mut Random) -> Data {
    let text = |random: &mut Random| {
        let texts = ["", "x", "%PATH%;a", "h\u{e9}\u{1F600}", "C:\\a b\\"];
        random.pick(&texts).to_string()
    };
    match random.below(7) {
        0 => Data::Dword(random.below(1 << 30) as u32),
        1 => Data::Qword(random.below(1 << 30) as u64 * 77_777_777),
        2 => Data::String(text(random)),
        3 => Data::ExpandString(text(random)),
        4 => Data::MultiString(vec!["a".into(); random.below(4)]),
        5 => Data::Binary(random.bytes(20)),
        _ => Data::Absent,
    }
}

fn random_wanted(random: &mut Random) -> RegistryValue {
    let keys = [
        "HKCU\\Software\\A",
        "HKCU\\Software\\A\\B\\C",
        "HKLM\\SOFTWARE\\Deep\\er\\still",
        "HKLM\\SOFTWARE\\Deep",
    ];
    let names = ["", "Name", "with\\slash", "caf\u{e9}"];
    let data = random_data(random);
    let (key, name) = (random.pick(&keys), random.pick(&names));
    value(key, name, data)
}

fn apply_and_undo(pc: &Pc, seed: u64) {
    let random = &mut Random::new(seed);
    let wanted = random_wanted(random);
    if random.chance() {
        let before = random.raw_value();
        pc.registry.set(&wanted.key, &wanted.name, &before).unwrap();
    } else if random.chance() {
        pc.registry
            .set(&wanted.key, "Other", &RawValue::dword(1))
            .unwrap();
    }
    let original = wanted.read(pc).unwrap();
    let mut record = wanted.record(pc, None).unwrap();
    wanted.apply(pc, &mut record).unwrap();
    let applied = wanted.read(pc).unwrap();
    assert_eq!(wanted.compare(&applied), Comparison::Same, "seed {seed}");
    assert!(
        !wanted.apply(pc, &mut record).unwrap().changed,
        "seed {seed}"
    );
    assert_eq!(wanted.read(pc).unwrap(), applied, "seed {seed}");

    let saved = serde_json::to_string(&record).unwrap();
    let mut record: Record<ValueState> = serde_json::from_str(&saved).unwrap();
    wanted.undo(pc, &mut record).unwrap();
    assert_eq!(wanted.read(pc).unwrap(), original, "seed {seed}");
    let mut record: Record<ValueState> = serde_json::from_str(&saved).unwrap();
    let again = wanted.undo(pc, &mut record).unwrap();
    assert_eq!(again, Outcome::default(), "seed {seed}");

    let by_hand = RawValue::text("by hand");
    pc.registry
        .set(&wanted.key, &wanted.name, &by_hand)
        .unwrap();
    let left = wanted.undo(pc, &mut record).unwrap();
    // It is nobody's edit where nix-win wrote nothing.
    let is_edit = applied.value != original.value;
    assert_eq!(left.changed_by_hand.is_some(), is_edit, "seed {seed}");
    assert!(!left.changed, "seed {seed}");
    assert_eq!(wanted.read(pc).unwrap().value, Some(by_hand), "seed {seed}");
}

#[test]
fn apply_then_undo_gives_back_any_value_in_memory() {
    for seed in 0..3000 {
        apply_and_undo(&FakePc::default().pc(), seed);
    }
}

#[test]
fn apply_then_undo_gives_back_any_value_in_the_real_registry() {
    for seed in 0..60 {
        let key = TestKey::new();
        apply_and_undo(&key.pc(), seed);
    }
}

#[test]
fn test_keys_that_come_and_go_at_once_leave_each_other_alone() {
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..100 {
                    let key = TestKey::new();
                    let registry = LiveRegistry::below(&key.0);
                    let made = Key::parse("HKCU\\Software\\A").unwrap();
                    registry.set(&made, "", &RawValue::dword(1)).unwrap();
                }
            });
        }
    });
}

#[test]
fn undoing_in_any_order_removes_the_keys_that_were_made_and_no_others() {
    for seed in 0..500 {
        let random = &mut Random::new(seed);
        let fake = FakePc::default();
        let pc = fake.pc();
        let old = value("HKLM\\SOFTWARE\\Deep", "Old", Data::Dword(1));
        if random.chance() {
            old.apply_once(&pc).unwrap();
        }
        let before = fake.world().clone();
        let mut wanted: Vec<RegistryValue> = Vec::new();
        for _ in 0..6 {
            let next = random_wanted(random);
            if !wanted.iter().any(|w| w.target() == next.target()) {
                wanted.push(next);
            }
        }
        let begin = |w| (w, RegistryValue::record(w, &pc, None).unwrap());
        let mut records: Vec<_> = wanted.iter().map(begin).collect();
        for (w, record) in &mut records {
            w.apply(&pc, record).unwrap();
        }
        while !records.is_empty() {
            let (w, mut record) = records.swap_remove(random.below(records.len()));
            w.undo(&pc, &mut record).unwrap();
        }
        assert_eq!(*fake.world(), before, "seed {seed}");
    }
}

#[test]
fn a_key_that_holds_something_else_stays() {
    let key = TestKey::new();
    let pc = key.pc();
    let wanted = value("HKLM\\SOFTWARE\\New\\Sub", "A", Data::Dword(1));
    let mut record = wanted.record(&pc, None).unwrap();
    wanted.apply(&pc, &mut record).unwrap();
    let new = Key::parse("HKLM\\SOFTWARE\\New").unwrap();
    pc.registry.set(&new, "Other", &RawValue::dword(2)).unwrap();
    wanted.undo(&pc, &mut record).unwrap();
    assert!(!pc.registry.key_exists(&new.below("Sub")).unwrap());
    assert_eq!(
        pc.registry.get(&new, "Other").unwrap(),
        Some(RawValue::dword(2))
    );
}

#[test]
fn a_value_added_in_a_later_generation_still_removes_the_key() {
    let fake = FakePc::default();
    let pc = fake.pc();
    let first = value("HKCU\\Software\\New", "A", Data::Dword(1));
    let second = value("HKCU\\Software\\New", "B", Data::Dword(1));
    let mut first_record = first.record(&pc, None).unwrap();
    first.apply(&pc, &mut first_record).unwrap();
    let mut second_record = second.record(&pc, None).unwrap();
    second.inherit_missing_keys(&mut second_record, &first_record);
    second.apply(&pc, &mut second_record).unwrap();
    first.undo(&pc, &mut first_record).unwrap();
    assert!(pc.registry.key_exists(&second.key).unwrap());
    second.undo(&pc, &mut second_record).unwrap();
    assert!(fake.world().registry.is_empty());
}

#[test]
fn a_link_is_refused_and_what_it_leads_to_stays() {
    let key = TestKey::new();
    let plain = LiveRegistry::below(&key.0);
    let target = Key::parse("HKCU\\Software\\Target").unwrap();
    let link = Key::parse("HKCU\\Software\\Link").unwrap();
    plain.set(&target, "Value", &RawValue::dword(1)).unwrap();
    links::create(
        &format!("{}\\{link}", key.0),
        &format!("{}\\{target}", key.0),
    );
    assert_eq!(plain.get(&link, "Value").unwrap(), Some(RawValue::dword(1)));

    let strict = LiveRegistry::below(&key.0).refusing_links();
    let refused = strict.set(&link, "Value", &RawValue::dword(2)).unwrap_err();
    assert!(
        format!("{refused:#}").contains("is a link to"),
        "{refused:#}"
    );
    let below = link.below("Made\\Deeper");
    assert!(strict.set(&below, "Value", &RawValue::dword(2)).is_err());
    assert!(!plain.key_exists(&target.below("Made")).unwrap());
    assert!(strict.delete_value(&link, "Value").is_err());
    assert!(strict.delete_key_if_empty(&link).is_err());
    assert_eq!(
        plain.get(&target, "Value").unwrap(),
        Some(RawValue::dword(1))
    );
    strict.set(&target, "Value", &RawValue::dword(3)).unwrap();
    strict.delete_value(&target, "Value").unwrap();
    strict.delete_key_if_empty(&target).unwrap();
    assert!(!plain.key_exists(&target).unwrap());
    let deep = target.below("Made\\Deeper");
    strict.set(&deep, "Value", &RawValue::dword(4)).unwrap();
    assert_eq!(plain.get(&deep, "Value").unwrap(), Some(RawValue::dword(4)));
}

#[test]
fn a_link_that_leads_nowhere_makes_no_key() {
    let key = TestKey::new();
    let plain = LiveRegistry::below(&key.0);
    let strict = LiveRegistry::below(&key.0).refusing_links();
    let target = Key::parse("HKCU\\Software\\Target").unwrap();
    let link = Key::parse("HKCU\\Software\\Link").unwrap();
    plain.set(&target, "Value", &RawValue::dword(1)).unwrap();
    let gone = target.below("Gone");
    links::create(&format!("{}\\{link}", key.0), &format!("{}\\{gone}", key.0));
    for below in [link.clone(), link.below("Deeper")] {
        assert!(strict.check_write(&below).is_err());
        assert!(strict.set(&below, "Value", &RawValue::dword(2)).is_err());
        assert!(!plain.key_exists(&gone).unwrap());
    }
    strict.check_write(&target.below("New\\Deeper")).unwrap();
    assert!(!plain.key_exists(&target.below("New")).unwrap());
}

#[test]
fn strings_that_differ_only_in_the_nul_at_the_end_are_the_same() {
    let fake = FakePc::default();
    let pc = fake.pc();
    let wanted = value("HKCU\\Software\\A", "S", Data::String("ab".into()));
    let bare = RawValue {
        kind: value::REG_SZ,
        bytes: wide(b"ab"),
    };
    pc.registry.set(&wanted.key, "S", &bare).unwrap();
    assert_eq!(wanted.compare(&wanted.read(&pc).unwrap()), Comparison::Same);
    let expand = value("HKCU\\Software\\A", "S", Data::ExpandString("ab".into()));
    assert!(matches!(
        expand.compare(&expand.read(&pc).unwrap()),
        Comparison::Differs(_)
    ));
}

fn wide(text: &[u8]) -> Vec<u8> {
    text.iter().flat_map(|b| [*b, 0]).collect()
}

#[test]
fn a_lost_value_is_not_an_absent_one() {
    let absent: ValueState =
        serde_json::from_value(json!({ "value": "absent", "missingKeys": [] })).unwrap();
    assert_eq!(absent.value, None);
    assert_eq!(serde_json::to_value(&absent).unwrap()["value"], "absent");
    for lost in [
        json!({}),
        json!({ "missingKeys": [] }),
        json!({ "value": null, "missingKeys": [] }),
        json!({ "value": "absent" }),
        json!({ "value": { "type": "REG_SZ" }, "missingKeys": [] }),
    ] {
        assert!(
            serde_json::from_value::<ValueState>(lost.clone()).is_err(),
            "{lost}"
        );
    }
}

#[test]
fn data_is_read_from_a_plan() {
    let read = |value: Value| serde_json::from_value::<Data>(value);
    for (json, data) in [
        (json!(1), Data::Dword(1)),
        (json!(-1), Data::Dword(u32::MAX)),
        (json!(true), Data::Dword(1)),
        (json!("x"), Data::String("x".into())),
        (
            json!(["a", "b"]),
            Data::MultiString(vec!["a".into(), "b".into()]),
        ),
        (
            json!({ "type": "qword", "value": 5_000_000_000u64 }),
            Data::Qword(5_000_000_000),
        ),
        (
            json!({ "type": "expandString", "value": "%A%" }),
            Data::ExpandString("%A%".into()),
        ),
        (
            json!({ "type": "binary", "value": "03ff" }),
            Data::Binary(vec![3, 255]),
        ),
        (json!({ "type": "absent" }), Data::Absent),
    ] {
        assert_eq!(read(json).unwrap(), data);
        assert_eq!(read(Value::from(data.clone())).unwrap(), data);
    }
    for refused in [
        json!(null),
        json!(5_000_000_000u64),
        json!(1.5),
        json!("a\0b"),
        json!(["a", ""]),
        json!({ "type": "absent", "value": 1 }),
        json!({ "type": "binary", "value": "0" }),
        json!({ "type": "binary", "value": "\u{20ac}a" }),
        json!({ "type": "dword" }),
        json!({ "type": "float", "value": 1 }),
        json!({ "type": "dword", "value": 1, "more": 1 }),
    ] {
        assert!(read(refused.clone()).is_err(), "{refused}");
    }
}

#[test]
fn keys_are_checked() {
    assert_eq!(
        Key::parse("HKEY_LOCAL_MACHINE\\SOFTWARE\\X\\").unwrap(),
        Key::parse("hklm\\software\\x").unwrap()
    );
    let mime = Key::parse("HKCU\\Software\\image/png").unwrap();
    assert_eq!(mime.path, "Software\\image/png");
    for refused in [
        "HKCR\\x",
        "HKCU\\",
        "HKCU\\a\\\\b",
        "HKCU",
        "HKCU\\a\0b",
        "\u{20ac}\u{20ac}",
    ] {
        assert!(Key::parse(refused).is_err(), "{refused:?}");
    }
}

#[test]
fn nova_nix_gets_what_it_can_take() {
    let takes = |key: &str, data| nova_nix_takes(&value(key, "V", data));
    let one = Data::Dword(1);
    assert!(takes("HKCU\\Software\\A", one.clone()));
    assert!(takes("HKCU\\Software\\PoliciesNot", one.clone()));
    for key in [
        "HKLM\\SOFTWARE\\A",
        "HKCU\\Software\\Policies",
        "HKCU\\SOFTWARE\\Policies\\Microsoft",
        "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Policies\\Explorer",
        "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\.txt\\UserChoice",
        "HKCU\\Environment",
    ] {
        assert!(!takes(key, one.clone()), "{key}");
    }
    assert!(!takes("HKCU\\Software\\A", Data::Absent));
    assert!(!takes("HKCU\\Software\\A", Data::Binary(vec![1])));
}

#[test]
fn administrator_rights_are_for_hklm_and_policies() {
    let admin = |key: &str| value(key, "V", Data::Dword(1)).needs_admin();
    assert!(admin("HKLM\\SOFTWARE\\A"));
    assert!(admin(
        "HKCU\\Software\\Policies\\Microsoft\\Windows\\Explorer"
    ));
    assert!(!admin("HKCU\\Software\\A"));
}
