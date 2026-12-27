use super::*;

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
