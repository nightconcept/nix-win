use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde_json::json;

use super::*;
use crate::hibernate::Power;
use crate::service::StartType;
use crate::testing::{FakePc, FakeService, Random};

type Between = Box<dyn Fn(&Path, &Store)>;

/// The administrator process as a call in this one, with a fake PC, and with the real folder checks
/// for the user of the test instead of for administrators.
struct InProcess {
    fake: FakePc,
    root: PathBuf,
    me: String,
    /// What another process does between the two halves: it gets the path of the plan.
    between: Option<Between>,
    launches: RefCell<Vec<Vec<String>>>,
    declines: bool,
}

impl InProcess {
    fn store(&self) -> Store {
        Store::of_user(self.root.clone(), &own_sid().unwrap())
    }
}

impl Launcher for InProcess {
    fn launch(&self, args: &[String]) -> Result<Option<u32>> {
        self.launches.borrow_mut().push(args.to_vec());
        if self.declines {
            return Ok(None);
        }
        let job = Job::parse(args)?;
        if let Some(between) = &self.between {
            between(&job.plan, &self.store());
        }
        let worked = serve_with(&job, &self.store(), &self.me, |_| Ok(self.fake.pc()));
        Ok(Some(u32::from(!worked.unwrap_or(false))))
    }
}

struct Bench {
    _temp: tempfile::TempDir,
    process: InProcess,
}

fn bench() -> Bench {
    let temp = tempfile::tempdir().unwrap();
    let fake = FakePc::default();
    for name in ["a", "b"] {
        let service = FakeService {
            startup_type: StartType::Automatic,
            running: true,
            driver: false,
        };
        fake.world().services.insert(name.into(), service);
    }
    let driver = FakeService {
        startup_type: StartType::Other(0),
        running: true,
        driver: true,
    };
    fake.world().services.insert("disk".into(), driver);
    Bench {
        process: InProcess {
            fake,
            root: temp.path().join("store"),
            me: own_sid().unwrap(),
            between: None,
            launches: RefCell::default(),
            declines: false,
        },
        _temp: temp,
    }
}

impl Bench {
    fn run(&self, operations: Vec<Operation>) -> Result<Elevated> {
        let pc = Pc {
            user_sid: own_sid()?,
            ..self.process.fake.pc()
        };
        run_with(&pc, operations, &self.process, &self.process.store())
    }

    fn results(&self, operations: Vec<Operation>) -> Vec<OperationResult> {
        match self.run(operations).unwrap() {
            Elevated::Ran(results) => results,
            Elevated::Declined => panic!("declined"),
        }
    }
}

fn apply(kind: &str, value: Value) -> Operation {
    let setting = json!({ "kind": kind, "value": value });
    serde_json::from_value(json!({ "do": "apply", "setting": setting })).unwrap()
}

fn service(name: &str) -> Operation {
    apply(
        "service",
        json!({ "name": name, "startupType": "disabled" }),
    )
}

fn dword(key: &str, name: &str) -> Operation {
    apply("registry", json!({ "key": key, "name": name, "value": 1 }))
}

const POLICY: &str = "HKCU\\Software\\Policies\\Microsoft\\Windows\\Explorer";

#[test]
fn operations_are_applied_and_undone_with_one_start_each() {
    let bench = bench();
    let fake = &bench.process.fake;
    let before = fake.world().clone();
    let wanted = vec![
        service("a"),
        dword("HKLM\\SOFTWARE\\Policies\\X", "V"),
        dword(POLICY, "LockedStartLayout"),
        apply("hibernate", json!({ "enable": true })),
        apply("machineVariable", json!({ "name": "X", "value": "1" })),
    ];
    let settings: Vec<Setting> = wanted
        .iter()
        .map(|operation| operation.setting().clone())
        .collect();
    let pc = fake.pc();
    let originals: Vec<Value> = settings.iter().map(|s| s.read(&pc).unwrap()).collect();
    let results = bench.results(wanted.clone());
    for (result, setting) in results.iter().zip(&settings) {
        let OperationResult::Done { outcome, after } = result else {
            panic!("{result:?}");
        };
        assert!(outcome.changed);
        assert_eq!(*after, After::State(setting.read(&pc).unwrap()));
    }
    assert_eq!(bench.process.launches.borrow().len(), 1);
    assert_eq!(fake.calls(), ["announce"]);

    let again = bench.results(wanted);
    assert_eq!(again.len(), settings.len());
    assert_eq!(
        bench.process.launches.borrow().len(),
        1,
        "no prompt when nothing changes"
    );

    let undo = settings.into_iter().zip(originals).rev();
    let undo = undo.map(|(setting, original)| Operation::Undo {
        applied: setting.read(&pc).unwrap(),
        setting,
        original,
    });
    let undone = bench.results(undo.collect());
    assert!(
        undone
            .iter()
            .all(|r| matches!(r, OperationResult::Done { .. }))
    );
    assert_eq!(*fake.world(), before);
    assert_eq!(bench.process.launches.borrow().len(), 2);
    assert_eq!(fake.calls(), ["announce", "announce"]);
}

#[test]
fn an_edit_by_hand_survives_the_elevated_step() {
    let mut bench = bench();
    let fake = bench.process.fake.clone();
    let pc = fake.pc();
    let wanted = vec![service("a"), dword("HKLM\\SOFTWARE\\X", "V")];
    let settings: Vec<Setting> = wanted.iter().map(|o| o.setting().clone()).collect();
    let originals: Vec<Value> = settings.iter().map(|s| s.read(&pc).unwrap()).collect();
    bench.results(wanted);
    let undo: Vec<Operation> = settings
        .iter()
        .zip(&originals)
        .map(|(setting, original)| Operation::Undo {
            setting: setting.clone(),
            original: original.clone(),
            applied: setting.read(&pc).unwrap(),
        })
        .collect();
    let edit = move || {
        let mut world = fake.world();
        let service = world.services.get_mut("a").unwrap();
        service.startup_type = StartType::Manual;
        drop(world);
        let by_hand = json!({ "key": "HKLM\\SOFTWARE\\X", "name": "V", "value": 5 });
        let by_hand = apply("registry", by_hand);
        by_hand.setting().apply(&fake.pc()).unwrap();
        fake.world().clone()
    };
    let edited = std::rc::Rc::new(RefCell::new(None));
    let while_prompted = edited.clone();
    bench.process.between = Some(Box::new(move |_, _| {
        *while_prompted.borrow_mut() = Some(edit());
    }));
    for launches in [2, 2] {
        for result in bench.results(undo.clone()) {
            let OperationResult::Done { outcome, .. } = result else {
                panic!("{result:?}")
            };
            assert!(outcome.changed_by_hand.is_some() && !outcome.changed);
        }
        let world = bench.process.fake.world().clone();
        assert_eq!(Some(world), *edited.borrow());
        assert_eq!(bench.process.launches.borrow().len(), launches);
    }
}

#[test]
fn nothing_to_do_starts_nothing() {
    let bench = bench();
    assert_eq!(bench.run(vec![]).unwrap(), Elevated::Ran(vec![]));
    let missing = bench.results(vec![service("not-here")]);
    assert!(
        matches!(&missing[0], OperationResult::Done { outcome, .. } if outcome.notes.len() == 1)
    );
    assert!(bench.process.launches.borrow().is_empty());
}

/// Hibernation that another program turns off right after the first look at it.
#[derive(Default)]
struct TurnedOff {
    reads: AtomicUsize,
    writes: Arc<AtomicUsize>,
}

impl Power for TurnedOff {
    fn can_hibernate(&self) -> Result<bool> {
        Ok(self.reads.fetch_add(1, Ordering::Relaxed) == 0)
    }

    fn set_hibernate(&self, _: bool) -> Result<()> {
        self.writes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

#[test]
fn the_normal_process_never_writes_what_needs_an_administrator() {
    let bench = bench();
    let on = || apply("hibernate", json!({ "enable": true }));
    let undo = Operation::Undo {
        setting: on().setting().clone(),
        original: json!(true),
        applied: json!(false),
    };
    for operation in [on(), undo] {
        let power = TurnedOff::default();
        let writes = power.writes.clone();
        let pc = Pc {
            user_sid: own_sid().unwrap(),
            power: Box::new(power),
            ..bench.process.fake.pc()
        };
        let ran = run_with(&pc, vec![operation], &bench.process, &bench.process.store());
        let done = OperationResult::Done {
            outcome: Outcome::default(),
            after: After::State(json!(true)),
        };
        assert_eq!(ran.unwrap(), Elevated::Ran(vec![done]));
        assert_eq!(writes.load(Ordering::Relaxed), 0);
        assert!(bench.process.launches.borrow().is_empty());
    }
}

#[test]
fn a_prompt_that_is_declined_changes_nothing() {
    let mut bench = bench();
    bench.process.declines = true;
    let before = bench.process.fake.world().clone();
    assert_eq!(bench.run(vec![service("a")]).unwrap(), Elevated::Declined);
    assert_eq!(*bench.process.fake.world(), before);
}

#[test]
fn one_failure_does_not_stop_or_hide_the_others() {
    let bench = bench();
    let script = |text: &str| {
        apply(
            "activationScript",
            json!({ "name": text, "text": text, "admin": true }),
        )
    };
    let results = bench.results(vec![
        service("a"),
        service("disk"),
        service("not-here"),
        script("exit 5"),
        script("fine"),
        service("b"),
    ]);
    let failed: Vec<bool> = results
        .iter()
        .map(|r| matches!(r, OperationResult::Failed { .. }))
        .collect();
    assert_eq!(failed, [false, true, false, true, false, false]);
    for (index, why) in [(1, "driver"), (3, "exit code 5")] {
        let OperationResult::Failed { error, .. } = &results[index] else {
            panic!("{:?}", results[index])
        };
        assert!(error.contains(why), "{error}");
    }
    let OperationResult::Done { outcome, .. } = &results[4] else {
        panic!("{:?}", results[4])
    };
    assert_eq!(outcome.output.as_deref(), Some("ran: fine"));
    let world = bench.process.fake.world();
    assert_eq!(world.services["b"].startup_type, StartType::Disabled);
}

/// Hibernation that changes and then reports an error.
struct Halfway {
    on: AtomicBool,
    readable: bool,
}

impl Power for Halfway {
    fn can_hibernate(&self) -> Result<bool> {
        let on = self.on.load(Ordering::Relaxed);
        if on && !self.readable {
            bail!("can't be read now");
        }
        Ok(on)
    }

    fn set_hibernate(&self, on: bool) -> Result<()> {
        self.on.store(on, Ordering::Relaxed);
        bail!("failed after the write")
    }
}

#[test]
fn a_failure_tells_what_is_there_afterwards() {
    for readable in [true, false] {
        let bench = bench();
        let plan = Plan {
            version: VERSION,
            operations: vec![apply("hibernate", json!({ "enable": true }))],
        };
        let pc = Pc {
            power: Box::new(Halfway {
                on: AtomicBool::new(false),
                readable,
            }),
            ..bench.process.fake.pc()
        };
        let plan = serde_json::to_value(plan).unwrap();
        let results = serve_raw_with(&bench, &plan, pc).unwrap();
        let OperationResult::Failed { error, after } = &results[0] else {
            panic!("{results:?}")
        };
        assert!(error.contains("failed after the write"));
        match after {
            After::State(state) => assert!(readable && *state == json!(true)),
            After::Unreadable(why) => assert!(!readable && why.contains("can't be read now")),
        }
    }
}

#[test]
fn a_plan_that_changed_after_hashing_is_refused() {
    for seed in 0..60 {
        let mut bench = bench();
        let before = bench.process.fake.world().clone();
        bench.process.between = Some(Box::new(move |plan, _| {
            let random = &mut Random::new(seed);
            let mut bytes = std::fs::read(plan).unwrap();
            let at = random.below(bytes.len());
            match random.below(4) {
                0 => bytes[at] ^= 1 << random.below(8),
                1 => bytes.insert(at, b' '),
                2 => bytes.truncate(at),
                _ => {
                    let text = String::from_utf8(bytes).unwrap();
                    bytes = text.replace("\"a\"", "\"b\"").into_bytes();
                }
            }
            std::fs::write(plan, bytes).unwrap();
        }));
        let refused = bench.run(vec![service("a")]).unwrap_err();
        assert!(
            refused.to_string().contains("was changed on its way"),
            "{refused:#}"
        );
        assert_eq!(*bench.process.fake.world(), before, "seed {seed}");
    }
}

fn serve_raw(bench: &Bench, plan: &Value) -> Result<Vec<OperationResult>> {
    serve_raw_with(bench, plan, bench.process.fake.pc())
}

fn serve_raw_with(bench: &Bench, plan: &Value, pc: Pc) -> Result<Vec<OperationResult>> {
    let bytes = serde_json::to_vec(plan)?;
    let file = bench._temp.path().join("plan.json");
    std::fs::write(&file, &bytes)?;
    let job = Job {
        plan: file,
        sha256: sha256(&bytes),
        run: store::new_run_name()?,
        user: own_sid()?,
    };
    let store = bench.process.store();
    serve_with(&job, &store, &bench.process.me, |_| Ok(pc))?;
    let count = plan["operations"].as_array().map_or(0, Vec::len);
    parse_results(
        &store.read_results(&job.run, &job.user)?,
        &job.sha256,
        count,
    )
}

#[test]
fn a_plan_with_anything_unknown_is_refused_as_a_whole() {
    let bench = bench();
    let before = bench.process.fake.world().clone();
    let good = serde_json::to_value(service("a")).unwrap();
    let hibernate = json!({ "kind": "hibernate", "value": { "enable": true } });
    for unknown in [
        json!({ "do": "run", "setting": hibernate }),
        json!({ "do": "apply", "setting": { "kind": "command", "value": { "line": "calc" } } }),
        json!({ "do": "apply", "setting": hibernate, "then": "calc" }),
        json!({ "do": "undo", "setting": hibernate, "original": true }),
        json!({ "do": "undo", "setting": hibernate, "applied": true }),
        json!({ "do": "undo", "setting": hibernate, "original": "on", "applied": true }),
        json!({ "do": "undo", "setting": hibernate, "original": null, "applied": true }),
        json!({ "do": "undo", "setting": hibernate, "original": true, "applied": null }),
        json!({ "do": "apply", "setting": { "kind": "startup", "value": { "name": "x" } } }),
    ] {
        let plan = json!({ "version": 1, "operations": [good, unknown] });
        let refused = serve_raw(&bench, &plan).unwrap_err().to_string();
        assert!(refused.contains("refused the plan"), "{unknown}: {refused}");
        assert_eq!(*bench.process.fake.world(), before, "{unknown}");
    }
    let newer = json!({ "version": 2, "operations": [good] });
    assert!(serve_raw(&bench, &newer).is_err());
    assert!(serve_raw(&bench, &json!({ "version": 1, "operations": [good] })).is_ok());
}

/// Every way to leave out or blank one part of a record.
fn damaged(record: &Value) -> Vec<Value> {
    let mut all = vec![json!({}), json!(7), json!("lost")];
    if !record.is_null() {
        all.push(json!(null));
    }
    if let Value::Object(fields) = record {
        for (name, field) in fields {
            let mut without = fields.clone();
            without.shift_remove(name);
            all.push(Value::Object(without));
            for worse in damaged(field) {
                let mut with = fields.clone();
                with[name] = worse;
                all.push(Value::Object(with));
            }
        }
    }
    all
}

#[test]
fn a_damaged_record_of_any_kind_refuses_the_whole_plan() {
    let bench = bench();
    let pc = bench.process.fake.pc();
    let task = json!({ "path": "\\x\\T", "create": { "program": "a", "triggers": [{ "type": "logon" }] } });
    for name in ["App.A_1_x64__h", "App.B_1_x64__h"] {
        bench.process.fake.world().provisioned.insert(name.into());
    }
    let ours: Setting =
        serde_json::from_value(json!({ "kind": "scheduledTask", "value": task })).unwrap();
    ours.apply(&pc).unwrap();
    for (kind, value) in [
        (
            "registry",
            json!({ "key": "HKLM\\SOFTWARE\\X", "name": "V", "value": 1 }),
        ),
        ("service", json!({ "name": "b", "startupType": "manual" })),
        (
            "service",
            json!({ "name": "none", "startupType": "manual" }),
        ),
        ("optionalFeature", json!({ "name": "wsl", "enable": true })),
        ("scheduledTask", task),
        ("scheduledTask", json!({ "path": "\\y\\None" })),
        ("deprovisionApp", json!({ "name": "App.A" })),
        ("hibernate", json!({ "enable": true })),
        ("machineVariable", json!({ "name": "X", "value": "1" })),
        ("machinePathEntry", json!({ "entry": "C:\\new" })),
        (
            "startup",
            json!({ "name": "x", "enable": false, "from": "hklm" }),
        ),
        (
            "startup",
            json!({ "name": "x.lnk", "enable": false, "from": "commonFolder" }),
        ),
        (
            "activationScript",
            json!({ "name": "x", "text": "x", "admin": true }),
        ),
    ] {
        let setting = json!({ "kind": kind, "value": value });
        let parsed: Setting = serde_json::from_value(setting.clone()).unwrap();
        let record = parsed.read(&pc).unwrap();
        parsed.check_state(&record).unwrap();
        let before = bench.process.fake.world().clone();
        let halves = damaged(&record).into_iter().flat_map(|bad| {
            let as_original = json!({ "original": bad, "applied": record });
            [as_original, json!({ "original": record, "applied": bad })]
        });
        for mut undo in halves {
            undo["do"] = json!("undo");
            undo["setting"] = setting.clone();
            let plan = json!({ "version": 1, "operations": [service("a"), undo] });
            let refused = serve_raw(&bench, &plan).unwrap_err().to_string();
            assert!(refused.contains("refused the plan"), "{undo}: {refused}");
            assert_eq!(*bench.process.fake.world(), before, "{undo}");
        }
    }
}

#[test]
fn another_administrator_never_writes_the_registry_of_the_user() {
    let mut bench = bench();
    bench.process.me = "S-1-5-21-9-9-9-500".into();
    let before = bench.process.fake.world().clone();
    let script = json!({ "name": "x", "text": "x", "admin": true });
    for operation in [
        dword(POLICY, "LockedStartLayout"),
        apply("activationScript", script),
    ] {
        let refused = bench.run(vec![service("a"), operation]).unwrap_err();
        assert!(refused.to_string().contains("another one"), "{refused:#}");
        assert_eq!(*bench.process.fake.world(), before);
    }
    bench.results(vec![service("a"), dword("HKLM\\SOFTWARE\\X", "V")]);
}

#[test]
fn a_result_that_a_normal_process_made_is_not_taken() {
    let mut bench = bench();
    let sid = own_sid().unwrap();
    bench.process.between = Some(Box::new(move |plan, store| {
        let bytes = std::fs::read(plan).unwrap();
        let made = store
            .create_run("00000000000000000000000000000000")
            .unwrap();
        let root = made.folder().parent().unwrap();
        std::fs::remove_dir(made.folder()).unwrap();
        let lines = format!(
            "{{\"line\":\"accepted\",\"sha256\":\"{}\"}}\n",
            sha256(&bytes)
        );
        std::fs::write(root.join("forged"), &lines).unwrap();
    }));
    bench.results(vec![service("a")]);
    let root = bench.process.root.clone();
    let store = bench.process.store();
    let folder = root.join("11111111111111111111111111111111");
    std::fs::create_dir(&folder).unwrap();
    std::fs::rename(root.join("forged"), folder.join("results.jsonl")).unwrap();
    let refused = store
        .read_results("11111111111111111111111111111111", &sid)
        .unwrap_err();
    assert!(
        refused.to_string().contains("wasn't made by"),
        "{refused:#}"
    );
}

#[test]
fn a_folder_that_others_can_write_or_a_link_is_not_used() {
    let temp = tempfile::tempdir().unwrap();
    let sid = own_sid().unwrap();
    let name = store::new_run_name().unwrap();
    let loose = temp.path().join("loose");
    std::fs::create_dir(&loose).unwrap();
    let refused = Store::of_user(loose, &sid).create_run(&name).err().unwrap();
    assert!(
        refused.to_string().contains("wasn't made by"),
        "{refused:#}"
    );

    let real = Store::of_user(temp.path().join("real"), &sid);
    real.create_run(&name).unwrap();
    assert!(
        real.create_run(&name).is_err(),
        "a run that is there already"
    );
    let link = temp.path().join("link");
    let made = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([&link, &temp.path().join("real")])
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let other = store::new_run_name().unwrap();
    let refused = Store::of_user(link, &sid).create_run(&other).err().unwrap();
    assert!(refused.to_string().contains("is a link"), "{refused:#}");
}

#[test]
fn the_plan_is_gone_after_the_run() {
    let bench = bench();
    bench.results(vec![service("a")]);
    let run = bench.process.launches.borrow()[0][5].clone();
    let left: Vec<_> = std::fs::read_dir(bench.process.root.join(run))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["results.jsonl"]);
}

#[test]
fn a_process_that_ends_early_leaves_the_rest_unknown() {
    let done = Line::Operation {
        index: 0,
        result: OperationResult::Failed {
            error: "x".into(),
            after: After::Unreadable("y".into()),
        },
    };
    let accepted = Line::Accepted {
        sha256: "ab".into(),
    };
    let line = |line: &Line| serde_json::to_string(line).unwrap();
    let text = format!("{}\n{}\n{{\"line\":\"oper", line(&accepted), line(&done));
    let results = parse_results(&text, "ab", 3).unwrap();
    assert!(matches!(results[0], OperationResult::Failed { .. }));
    assert_eq!(
        results[1..],
        [OperationResult::Unknown, OperationResult::Unknown]
    );
    assert!(parse_results(&text, "cd", 3).is_err());
    assert!(parse_results("", "ab", 3).is_err());
}

#[test]
fn protected_places_are_refused() {
    let cv = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion";
    let nt = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
    let control = "HKLM\\SYSTEM\\CurrentControlSet\\Control";
    let ifeo = "Microsoft\\Windows NT\\CurrentVersion\\Image File Execution Options";
    for (key, name) in [
        (format!("HKLM\\SOFTWARE\\{ifeo}\\sethc.exe"), "Debugger"),
        (
            format!("HKLM\\SOFTWARE\\WOW6432Node\\{ifeo}\\x.exe"),
            "Debugger",
        ),
        (format!("HKLM\\{nt}\\Winlogon"), "Shell"),
        (format!("HKEY_LOCAL_MACHINE\\{nt}\\Winlogon"), "userinit"),
        (format!("HKLM\\{nt}\\Windows"), "AppInit_DLLs"),
        (format!("HKLM\\{cv}\\Run"), "Evil"),
        (format!("HKLM\\{cv}\\RunOnce"), "Evil"),
        (format!("HKLM\\{cv}\\Policies\\Explorer\\Run"), "Evil"),
        (format!("HKCU\\{cv}\\Policies\\Explorer\\Run"), "Evil"),
        (
            "HKLM\\SOFTWARE\\Classes\\CLSID\\{x}\\InprocServer32".into(),
            "",
        ),
        (
            "HKLM\\SYSTEM\\CurrentControlSet\\Services\\WerSvc".into(),
            "ImagePath",
        ),
        (
            "HKLM\\SYSTEM\\ControlSet001\\Services\\WerSvc".into(),
            "Start",
        ),
        (
            "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Lsa".into(),
            "Security Packages",
        ),
        (
            "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager".into(),
            "BootExecute",
        ),
        (
            "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment".into(),
            "Path",
        ),
        ("HKCU\\Software\\Microsoft".into(), "Own"),
        (
            format!("HKLM\\{nt}\\Winlogon\\GPExtensions\\{{x}}"),
            "DllName",
        ),
        (format!("HKLM\\{nt}\\AeDebug"), "Debugger"),
        (
            format!("HKLM\\{cv}\\Authentication\\Credential Providers\\{{x}}"),
            "",
        ),
        (
            format!("{control}\\Session Manager"),
            "PendingFileRenameOperations",
        ),
        (format!("{control}\\Session Manager\\SubSystems"), "Windows"),
        (format!("{control}\\Print\\Providers\\x"), "Name"),
        (format!("{control}\\SafeBoot"), "AlternateShell"),
        (
            "HKLM\\SOFTWARE\\Microsoft\\Command Processor".into(),
            "AutoRun",
        ),
        (
            "HKCU\\Software\\Policies\\Microsoft\\Windows\\Control Panel\\Desktop".into(),
            "SCRNSAVE.EXE",
        ),
    ] {
        assert!(check(&dword(&key, name)).is_err(), "{key}\\{name}");
    }
    for (key, name) in [
        (
            "HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\System".into(),
            "PublishUserActivities",
        ),
        (format!("HKLM\\{cv}\\Policies\\System"), "EnableLUA"),
        (format!("HKLM\\{nt}\\Winlogon"), "AutoRestartShell"),
        (format!("HKLM\\{cv}\\RunNot"), "X"),
        (format!("HKLM\\{cv}\\Authentication\\LogonUI"), "X"),
        (
            "HKLM\\SOFTWARE\\Microsoft\\Command Processor".into(),
            "CompletionChar",
        ),
        (
            "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Power".into(),
            "X",
        ),
        (POLICY.into(), "StartLayoutFile"),
    ] {
        check(&dword(&key, name)).unwrap();
    }
}

#[test]
fn a_recorded_state_can_not_reach_anywhere_else() {
    let undo = |kind: &str, value: Value, original: Value| {
        let setting = json!({ "kind": kind, "value": value });
        let undo = json!({
            "do": "undo", "setting": setting, "original": original, "applied": original,
        });
        check(&serde_json::from_value(undo).unwrap())
    };
    let value = json!({ "key": "HKLM\\SOFTWARE\\A\\B", "name": "", "value": 1 });
    let keys = |keys: &[&str]| json!({ "value": "absent", "missingKeys": keys });
    undo("registry", value.clone(), keys(&["HKLM\\SOFTWARE\\A"])).unwrap();
    assert!(undo("registry", value.clone(), keys(&["HKLM\\SOFTWARE\\Other"])).is_err());
    assert!(undo("registry", value, keys(&["HKCU\\SOFTWARE\\A"])).is_err());

    let off = json!({ "name": "x", "enable": false, "from": "hklm" });
    let state = |key: &str| json!({ "entry": { "run": keys(&[]) }, "approved": keys(&[key]) });
    let approved = "HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved";
    undo("startup", off.clone(), state(approved)).unwrap();
    assert!(undo("startup", off, state("HKLM\\SYSTEM")).is_err());

    let variable = json!({ "name": "X", "value": "1" });
    let binary = json!({ "value": { "type": "REG_BINARY", "hex": "00" }, "missingKeys": [] });
    undo("machineVariable", variable.clone(), binary).unwrap();
    assert!(undo("machineVariable", variable, keys(&["HKLM\\SOFTWARE\\A"])).is_err());

    let task = json!({ "path": "\\A\\B", "enable": true });
    let theirs = json!({ "task": { "enabled": true, "ownXml": "<Task/>" }, "missingFolders": [] });
    assert!(undo("scheduledTask", task.clone(), theirs).is_err());
    let folder = json!({ "task": "absent", "missingFolders": ["\\C"] });
    assert!(undo("scheduledTask", task, folder).is_err());
}

#[test]
fn a_unit_test_can_not_get_at_the_real_pc() {
    assert!(Pc::live().is_err());
    let launcher = SelfAsAdministrator {
        program: "C:\\none.exe".into(),
        arguments: Vec::new(),
    };
    assert!(launcher.launch(&[]).is_err());
}

#[test]
fn arguments_reach_the_other_process_as_they_are() {
    let job = Job {
        plan: "C:\\Users\\a b\\plan.json".into(),
        sha256: "ab".repeat(32),
        run: "0f".repeat(16),
        user: "S-1-5-21-1-2-3-1001".into(),
    };
    assert_eq!(Job::parse(&job.to_args()).unwrap(), job);
    let line = command_line(job.to_args().into_iter()).unwrap();
    assert!(line.starts_with("\"--plan\" \"C:\\Users\\a b\\plan.json\" \"--sha256\""));
    assert!(command_line(["a\"b".to_string()].into_iter()).is_err());
    for (at, bad) in [
        (3, "ab"),
        (5, "..\\x"),
        (7, "S-1-5)(A;;FA;;;WD"),
        (0, "--other"),
    ] {
        let mut args = job.to_args();
        args[at] = bad.into();
        assert!(Job::parse(&args).is_err(), "{bad}");
    }
    assert!(Job::parse(&[]).is_err());
}

#[test]
fn a_process_without_administrator_rights_does_nothing() {
    if !is_elevated().unwrap() {
        let args = Job {
            plan: "C:\\none.json".into(),
            sha256: "ab".repeat(32),
            run: "0f".repeat(16),
            user: own_sid().unwrap(),
        };
        assert_eq!(serve(&args.to_args()), 2);
    }
    assert_eq!(serve(&[]), 2);
}
