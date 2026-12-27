use super::*;

fn manager(program: &str) -> Setting {
    let program = format!("C:\\{program}.exe");
    setting("fileManager", json!({ "program": program }))
}

fn absent(key: &str, name: &str) -> Setting {
    registry(key, name, json!({ "type": "absent" }))
}

fn arke_class() -> (String, String) {
    let class = all_values_of_a_file_manager().into_iter();
    let mut class = class.filter(|value| value.key.to_string().ends_with("LocalServer32"));
    let class = class.next().unwrap();
    (class.key.to_string(), class.name)
}

fn value_of(bench: &Bench, key: &str, name: &str) -> Option<String> {
    let pc = bench.fake.pc();
    let value = pc.registry.get(&Key::parse(key).unwrap(), name).unwrap();
    value.map(|value| value.to_string())
}

fn bench_with_programs() -> Bench {
    let bench = bench();
    for program in ["C:\\arke.exe", "C:\\other.exe"] {
        let pc = bench.fake.pc();
        pc.files.write(program.as_ref(), b"").unwrap();
    }
    bench
}

#[test]
fn a_place_waits_for_every_setting_that_still_has_it() {
    let (class, name) = arke_class();
    let off = |command: Option<&str>| {
        let mut value = json!({ "name": "App", "enable": false });
        if let Some(command) = command {
            value["command"] = json!(command);
        }
        setting("startup", value)
    };
    for (key, name, first, next) in [
        (
            RUN,
            "App",
            vec![off(None), absent(RUN, "App")],
            off(Some("ours.exe")),
        ),
        (
            class.as_str(),
            name.as_str(),
            vec![manager("other"), absent(&class, &name)],
            manager("arke"),
        ),
    ] {
        for writes in 0.. {
            let bench = bench_with_programs();
            put(&bench.fake.pc(), key, name, "theirs");
            bench.switch(&bench.plan("1", first.clone()));
            let next = bench.plan("2", vec![next.clone()]);
            bench.fake.refuse_after(writes, false);
            let _ = bench.try_switch(&next, Target::Config, false);
            let refused = bench.fake.refuse_none();
            assert_eq!(bench.switch(&next).problems, [""; 0], "{writes}");
            assert_eq!(bench.restore().left, [""; 0], "{writes}");
            let now = value_of(&bench, key, name);
            assert_eq!(now.as_deref(), Some("\"theirs\""), "{key} after {writes}");
            if !refused {
                break;
            }
        }
    }
}

#[test]
fn a_rollback_across_a_change_of_kind_says_what_to_run() {
    let bench = bench();
    let key = "HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";
    let raw = registry(key, "App", json!({ "type": "binary", "value": "0300" }));
    let entry = json!({ "name": "App", "enable": false, "from": "hklm" });
    let (raw, nothing, entry) = (
        bench.plan("1", vec![raw]),
        bench.plan("2", vec![]),
        bench.plan("3", vec![setting("startup", entry)]),
    );
    bench.switch(&raw);
    bench.switch(&nothing);
    bench.switch(&entry);
    let refused = bench.try_switch(&raw, Target::Generation(1), true);
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("--switch-generation 1"), "{refused}");
    assert!(!refused.contains("take both out"), "{refused}");
    // As it says.
    bench.switch(&nothing);
    assert_eq!(bench.rollback(&raw, 1).problems, [""; 0]);
}
