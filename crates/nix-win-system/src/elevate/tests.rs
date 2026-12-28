use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde_json::{Value, json};

use super::outlived::Outlived;
use super::*;
use crate::hibernate::Power;
use crate::service::StartType;
use crate::testing::{FakePc, FakeService, Random};

type Between = Box<dyn Fn(&Path, &Store)>;

// The administrator process as a call in this one, with a fake PC, and with the real folder checks
// for the user of the test instead of for administrators.
struct InProcess {
    fake: FakePc,
    root: PathBuf,
    me: String,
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
    process: InProcess,
    turn: Turn,
    temp: tempfile::TempDir,
}

const SILENT: &dyn Fn(&str) = &|text| panic!("{text}");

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
        turn: Turn::take(&temp.path().join("state"), SILENT).unwrap(),
        temp,
    }
}

impl Bench {
    fn run(&self, settings: Vec<Setting>) -> Result<Elevated> {
        let pc = self.process.fake.pc();
        self.run_operations(settings.into_iter().map(|s| applying(&pc, s)).collect())
    }

    fn run_operations(&self, operations: Vec<Operation>) -> Result<Elevated> {
        let pc = Pc {
            user_sid: own_sid()?,
            ..self.process.fake.pc()
        };
        run_with(
            &pc,
            operations,
            &self.turn,
            &self.process,
            &self.process.store(),
        )
    }

    fn results(&self, settings: Vec<Setting>) -> Vec<OperationResult> {
        results(self.run(settings))
    }
}

fn results(ran: Result<Elevated>) -> Vec<OperationResult> {
    match ran.unwrap() {
        Elevated::Ran(results) => results,
        other => panic!("{other:?}"),
    }
}

fn refusal(ran: Result<Elevated>) -> String {
    match ran.unwrap() {
        Elevated::Refused(reason) => reason,
        other => panic!("{other:?}"),
    }
}

fn applying(pc: &Pc, setting: Setting) -> Operation {
    let record = setting.record(pc, None).unwrap();
    applying_with(pc, setting, record)
}

fn applying_with(pc: &Pc, setting: Setting, record: Record) -> Operation {
    let found = setting.read(pc).unwrap();
    Operation::Apply {
        setting,
        record,
        found,
    }
}

fn undoing(setting: &Setting, original: Value, applied: Value) -> Operation {
    let record = json!({ "original": original, "applied": applied, "stage": "closed" });
    Operation::Undo {
        setting: setting.clone(),
        record: serde_json::from_value(record).unwrap(),
    }
}

fn apply(kind: &str, value: Value) -> Setting {
    serde_json::from_value(json!({ "kind": kind, "value": value })).unwrap()
}

fn service(name: &str) -> Setting {
    apply(
        "service",
        json!({ "name": name, "startupType": "disabled" }),
    )
}

fn dword(key: &str, name: &str) -> Setting {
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
    let pc = fake.pc();
    let mut undo = Vec::new();
    for (result, setting) in bench.results(wanted.clone()).into_iter().zip(&wanted) {
        let OperationResult::Done { outcome, record } = result else {
            panic!("{result:?}");
        };
        assert!(outcome.changed);
        assert_eq!(record.applied, setting.read(&pc).unwrap());
        let setting = setting.clone();
        undo.insert(0, Operation::Undo { setting, record });
    }
    assert_eq!(bench.process.launches.borrow().len(), 1);
    assert_eq!(fake.calls(), ["announce"]);

    let again = bench.results(wanted);
    assert_eq!(again.len(), undo.len());
    assert_eq!(
        bench.process.launches.borrow().len(),
        1,
        "no prompt when nothing changes"
    );

    let undone = results(bench.run_operations(undo));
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
    let originals: Vec<Value> = wanted.iter().map(|s| s.read(&pc).unwrap()).collect();
    bench.results(wanted.clone());
    let undo: Vec<Operation> = wanted
        .iter()
        .zip(originals)
        .map(|(setting, original)| undoing(setting, original, setting.read(&pc).unwrap()))
        .collect();
    let edit = move || {
        let mut world = fake.world();
        let service = world.services.get_mut("a").unwrap();
        service.startup_type = StartType::Manual;
        drop(world);
        let by_hand = json!({ "key": "HKLM\\SOFTWARE\\X", "name": "V", "value": 5 });
        let by_hand = apply("registry", by_hand);
        by_hand.apply_once(&fake.pc()).unwrap();
        fake.world().clone()
    };
    let edited = std::rc::Rc::new(RefCell::new(None));
    let while_prompted = edited.clone();
    bench.process.between = Some(Box::new(move |_, _| {
        *while_prompted.borrow_mut() = Some(edit());
    }));
    for launches in [2, 2] {
        for result in results(bench.run_operations(undo.clone())) {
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
fn what_someone_else_writes_while_the_prompt_is_open_is_not_replaced() {
    let mut bench = bench();
    let fake = bench.process.fake.clone();
    let wanted = dword("HKLM\\SOFTWARE\\X", "V");
    let by_hand = json!({ "key": "HKLM\\SOFTWARE\\X", "name": "V", "value": 5 });
    let by_hand = apply("registry", by_hand);
    let edit = by_hand.clone();
    bench.process.between = Some(Box::new(move |_, _| {
        edit.apply_once(&fake.pc()).unwrap();
    }));
    let results = bench.results(vec![wanted, service("a")]);
    let OperationResult::Failed { error, .. } = &results[0] else {
        panic!("{results:?}")
    };
    assert!(error.contains("stays as it is"), "{error}");
    assert!(matches!(results[1], OperationResult::Done { .. }));
    let live = by_hand.read(&bench.process.fake.pc()).unwrap();
    assert_eq!(by_hand.compare(&live).unwrap(), crate::Comparison::Same);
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

#[derive(Default)]
struct TurnedOffAfterOneRead {
    reads: AtomicUsize,
    writes: Arc<AtomicUsize>,
}

impl Power for TurnedOffAfterOneRead {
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
    let is_off = json!({ "original": false, "applied": false, "stage": "open" });
    let apply = Operation::Apply {
        setting: on(),
        record: serde_json::from_value(is_off).unwrap(),
        found: json!(false),
    };
    let undo = undoing(&on(), json!(true), json!(false));
    for operation in [apply, undo] {
        let power = TurnedOffAfterOneRead::default();
        let writes = power.writes.clone();
        let pc = Pc {
            user_sid: own_sid().unwrap(),
            power: Box::new(power),
            ..bench.process.fake.pc()
        };
        let ran = run_with(
            &pc,
            vec![operation],
            &bench.turn,
            &bench.process,
            &bench.process.store(),
        );
        for result in results(ran) {
            let OperationResult::Done { outcome, .. } = result else {
                panic!("{result:?}")
            };
            assert_eq!(outcome, Outcome::default());
        }
        assert_eq!(writes.load(Ordering::Relaxed), 0);
        assert!(bench.process.launches.borrow().is_empty());
    }
}

#[test]
fn a_prompt_that_is_declined_changes_nothing() {
    let mut bench = bench();
    bench.process.declines = true;
    let before = bench.process.fake.world().clone();
    let declined = bench.run(vec![service("a")]).unwrap();
    assert_eq!(declined, Elevated::Declined);
    assert_eq!(*bench.process.fake.world(), before);
}

#[test]
fn a_foreign_change_after_a_declined_or_refused_plan_comes_back_at_undo() {
    let key = "HKLM\\SOFTWARE\\Pro";
    let value = |value: &str| {
        let value = json!({ "key": key, "name": "V", "value": value });
        apply("registry", value)
    };
    let protected = dword("HKLM\\SOFTWARE\\Microsoft\\Command Processor", "AutoRun");
    for refused_by in [None, Some("this process"), Some("the administrator")] {
        let mut bench = bench();
        let fake = bench.process.fake.clone();
        let pc = fake.pc();
        value("A").apply_once(&pc).unwrap();
        let wanted = [value("B"), service("b")];
        fake.world().services.get_mut("b").unwrap().startup_type = StartType::Disabled;
        let mut settings = wanted.to_vec();
        match refused_by {
            None => bench.process.declines = true,
            Some("this process") => settings.push(protected.clone()),
            Some(_) => {
                bench.process.me = "S-1-5-21-9-9-9-500".into();
                settings.push(dword(POLICY, "LockedStartLayout"));
            }
        }
        let records = wanted.each_ref().map(|s| s.record(&pc, None).unwrap());
        match bench.run(settings).unwrap() {
            Elevated::Declined if refused_by.is_none() => {}
            Elevated::Refused(_) if refused_by.is_some() => {}
            other => panic!("{other:?}"),
        };

        value("C").apply_once(&pc).unwrap();
        fake.world().services.get_mut("b").unwrap().startup_type = StartType::Manual;
        let before = fake.world().clone();
        bench.process.declines = false;
        let again = wanted.iter().zip(&records).map(|(setting, record)| {
            let record = setting.record(&pc, Some(record)).unwrap();
            applying_with(&pc, setting.clone(), record)
        });
        let done = results(bench.run_operations(again.collect()));
        let undo = done.into_iter().zip(&wanted).map(|(result, setting)| {
            let OperationResult::Done { record, .. } = result else {
                panic!("{result:?}")
            };
            let setting = setting.clone();
            Operation::Undo { setting, record }
        });
        results(bench.run_operations(undo.collect()));
        assert_eq!(*fake.world(), before, "{refused_by:?}");
    }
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
        script("exit 7"),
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
    for (index, why) in [(1, "exit code 7"), (3, "exit code 5")] {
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

struct FailsAfterItsWrite {
    on: AtomicBool,
    readable: bool,
}

impl Power for FailsAfterItsWrite {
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
        let wanted = apply("hibernate", json!({ "enable": true }));
        let plan = Plan {
            version: VERSION,
            operations: vec![applying(&bench.process.fake.pc(), wanted)],
        };
        let pc = Pc {
            power: Box::new(FailsAfterItsWrite {
                on: AtomicBool::new(false),
                readable,
            }),
            ..bench.process.fake.pc()
        };
        let plan = serde_json::to_value(plan).unwrap();
        let Answer::Ran(results) = serve_raw_with(&bench, &plan, pc) else {
            panic!("refused")
        };
        let OperationResult::Failed { error, record } = &results[0] else {
            panic!("{results:?}")
        };
        assert!(error.contains("failed after the write"));
        assert_eq!(record.original, json!(false));
        assert_eq!(record.applied, json!(readable));
        assert_eq!(record.in_doubt(), !readable);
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
        let refused = refusal(bench.run(vec![service("a")]));
        assert!(refused.contains("was changed on its way"), "{refused}");
        assert_eq!(*bench.process.fake.world(), before, "seed {seed}");
    }
}

fn serve_raw(bench: &Bench, plan: &Value) -> Answer {
    serve_raw_with(bench, plan, bench.process.fake.pc())
}

fn refused_raw(answer: Answer) -> String {
    match answer {
        Answer::Refused(reason) => reason,
        Answer::Ran(results) => panic!("{results:?}"),
    }
}

fn serve_raw_with(bench: &Bench, plan: &Value, pc: Pc) -> Answer {
    try_serve_raw(bench, plan, pc).unwrap()
}

fn try_serve_raw(bench: &Bench, plan: &Value, pc: Pc) -> Result<Answer> {
    let bytes = serde_json::to_vec(plan)?;
    let file = bench.temp.path().join("plan.json");
    std::fs::write(&file, &bytes)?;
    let job = Job {
        plan: file,
        sha256: sha256(&bytes),
        run: store::new_run_name()?,
        user: own_sid()?,
        state: bench.turn.folder.clone(),
        turn: bench.turn.name.clone(),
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
    let good = applying(&bench.process.fake.pc(), service("a"));
    let good = serde_json::to_value(good).unwrap();
    let hibernate = json!({ "kind": "hibernate", "value": { "enable": true } });
    let command = json!({ "kind": "command", "value": { "line": "calc" } });
    let record = json!({ "original": true, "applied": true, "stage": "closed" });
    let with = |name: &str, value: Value| {
        let mut record = record.clone();
        record[name] = value;
        record
    };
    let own_startup = apply("startup", json!({ "name": "x" }));
    let applying_startup = applying(&bench.process.fake.pc(), own_startup);
    let applying_startup = serde_json::to_value(applying_startup).unwrap();
    for unknown in [
        json!({ "do": "run", "setting": hibernate, "record": record }),
        json!({ "do": "apply", "setting": command, "record": record, "found": true }),
        json!({ "do": "apply", "setting": hibernate, "record": record, "found": true, "then": "calc" }),
        json!({ "do": "apply", "setting": hibernate, "found": true }),
        json!({ "do": "apply", "setting": hibernate, "record": record }),
        json!({ "do": "apply", "setting": hibernate, "record": record, "found": "on" }),
        json!({ "do": "apply", "setting": hibernate, "record": with("original", json!("on")), "found": true }),
        json!({ "do": "undo", "setting": hibernate, "record": with("original", json!("on")) }),
        json!({ "do": "undo", "setting": hibernate, "record": with("original", json!(null)) }),
        json!({ "do": "undo", "setting": hibernate, "record": with("applied", json!(null)) }),
        json!({ "do": "undo", "setting": hibernate, "record": with("stage", json!("done")) }),
        json!({ "do": "undo", "setting": hibernate, "record": with("more", json!(1)) }),
        json!({ "do": "undo", "setting": hibernate, "record": { "applied": true } }),
        applying_startup,
    ] {
        let plan = json!({ "version": 1, "operations": [good, unknown] });
        refused_raw(serve_raw(&bench, &plan));
        assert_eq!(*bench.process.fake.world(), before, "{unknown}");
    }
    let newer = json!({ "version": 2, "operations": [good] });
    refused_raw(serve_raw(&bench, &newer));
    let known = serve_raw(&bench, &json!({ "version": 1, "operations": [good] }));
    assert!(matches!(known, Answer::Ran(_)));
}

// Whether a plan is refused before the service operation that comes first in it.
fn assert_refuses_all(bench: &Bench, operation: Operation, pc: Pc, why: &str) {
    let fake = &bench.process.fake;
    let first = applying(&fake.pc(), service("a"));
    let before = fake.world().clone();
    let plan = json!({ "version": 1, "operations": [first, operation] });
    let refused = refused_raw(serve_raw_with(bench, &plan, pc));
    assert!(refused.contains(why), "{refused}");
    assert_eq!(*fake.world(), before, "{refused}");
}

#[test]
fn what_this_pc_does_not_allow_is_refused_before_the_first_write() {
    let bench = bench();
    let fake = &bench.process.fake;
    let pc = || fake.pc();
    let theirs = crate::FoundTask {
        enabled: true,
        xml: "<Task />".into(),
    };
    fake.world().tasks.insert("\\theirs".into(), theirs);
    let state = |start: &str| json!({ "startupType": start, "running": "running" });
    let disk = service("disk");
    let driver = "disk is a driver";
    assert_refuses_all(&bench, applying(&pc(), disk.clone()), pc(), driver);
    let undo = undoing(&disk, state("manual"), disk.read(&pc()).unwrap());
    assert_refuses_all(&bench, undo, pc(), driver);

    let create = json!({ "program": "a", "triggers": [{ "type": "logon" }] });
    let task = apply(
        "scheduledTask",
        json!({ "path": "\\Theirs", "create": create }),
    );
    // Only the record can tell this one, so it holds up nothing else.
    let of_theirs = json!({ "version": 1, "operations": [applying(&pc(), task)] });
    let Answer::Ran(results) = serve_raw(&bench, &of_theirs) else {
        panic!("the whole plan was refused");
    };
    let why = "a task that nix-win didn't make";
    assert!(matches!(&results[0], OperationResult::Failed { error, .. } if error.contains(why)));
    assert_eq!(fake.world().tasks["\\theirs"].xml, "<Task />");

    let path = "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment";
    let path = apply(
        "registry",
        json!({ "key": path, "name": "Path", "value": 5 }),
    );
    let entry = apply("machinePathEntry", json!({ "entry": "C:\\New" }));
    let entry = applying(&pc(), entry);
    path.apply_once(&pc()).unwrap();
    assert_refuses_all(&bench, entry, pc(), "Path isn't text");
}

#[test]
fn a_registry_link_is_refused_before_the_first_write() {
    use crate::registry::LiveRegistry;
    use crate::registry::tests::{TestKey, links};
    let bench = bench();
    let key = TestKey::new();
    let live = || Pc {
        registry: Box::new(LiveRegistry::below(&key.0).refusing_links()),
        ..bench.process.fake.pc()
    };
    let target = dword("HKCU\\Software\\Policies\\Target", "V");
    target.apply_once(&live()).unwrap();
    let at = |name: &str| format!("{}\\HKCU\\Software\\Policies\\{name}", key.0);
    links::create(&at("Link"), &at("Target"));
    let through = dword("HKCU\\Software\\Policies\\Link", "W");
    let operation = applying(&live(), through.clone());
    assert_refuses_all(&bench, operation, live(), "is a link to");
    let there = dword("HKCU\\Software\\Policies\\Link", "V");
    let absent = through.read(&live()).unwrap();
    let undo = undoing(&there, absent, there.read(&live()).unwrap());
    assert_refuses_all(&bench, undo, live(), "is a link to");
}

#[test]
fn a_recorded_task_that_is_not_complete_refuses_the_whole_plan() {
    let bench = bench();
    let pc = bench.process.fake.pc();
    let create = json!({ "program": "a.exe", "triggers": [{ "type": "logon" }] });
    let value = json!({ "path": "\\T", "create": create });
    let task = apply("scheduledTask", value);
    let mut record = task.record(&pc, None).unwrap();
    task.apply(&pc, &mut record).unwrap();
    let whole = task.read(&pc).unwrap();
    let xml = whole["task"]["ownXml"].as_str().unwrap();
    let source = "<RegistrationInfo><Source>nix-win</Source></RegistrationInfo>";
    assert!(xml.contains(source), "{xml}");
    let element = |name: &str| {
        let start = xml.find(&format!("<{name}")).unwrap();
        let end = xml.find(&format!("</{name}>")).unwrap() + name.len() + 3;
        &xml[start..end]
    };
    let mut bad = vec![
        source.to_string(),
        format!("<Task>{source}</Task>"),
        xml[..xml.len() - 8].to_string(),
        xml.replace("</Task>", ""),
        xml.replace("a.exe", " "),
    ];
    for part in ["Triggers", "Principals", "Settings", "Actions", "Command"] {
        bad.push(xml.replace(element(part), ""));
    }
    for bad in bad {
        let mut state = whole.clone();
        state["task"]["ownXml"] = json!(bad);
        for undo in [
            undoing(&task, state.clone(), whole.clone()),
            undoing(&task, whole.clone(), state),
        ] {
            assert_refuses_all(&bench, undo, bench.process.fake.pc(), "recorded state");
        }
    }
    check(&undoing(&task, whole.clone(), whole)).unwrap();
}

#[test]
fn undoing_a_script_says_that_nothing_goes_back() {
    let bench = bench();
    let pc = bench.process.fake.pc();
    let before = bench.process.fake.world().clone();
    for admin in [false, true] {
        let value = json!({ "name": "x", "text": "x", "admin": admin });
        let script = apply("activationScript", value);
        let mut record = script.record(&pc, None).unwrap();
        let note = "can't undo a script";
        let undone = script.undo(&pc, &mut record).unwrap();
        assert!(!undone.changed && undone.notes[0].contains(note));
        if admin {
            let undo = Operation::Undo {
                setting: script,
                record,
            };
            let undone = results(bench.run_operations(vec![undo]));
            let OperationResult::Done { outcome, .. } = &undone[0] else {
                panic!("{undone:?}");
            };
            assert!(!outcome.changed && outcome.notes[0].contains(note));
        }
    }
    assert!(bench.process.launches.borrow().is_empty());
    assert_eq!(*bench.process.fake.world(), before);
}

#[test]
fn undoing_a_startup_entry_of_everyone_leaves_its_command() {
    let bench = bench();
    let pc = bench.process.fake.pc();
    let run = "HKLM\\Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    let entry = |command: &str| {
        apply(
            "registry",
            json!({ "key": run, "name": "App", "value": command }),
        )
    };
    entry("planted").apply_once(&pc).unwrap();
    let value = json!({ "name": "App", "enable": false, "from": "hklm" });
    let off = apply("startup", value);
    let original = off.read(&pc).unwrap();
    entry("theirs").apply_once(&pc).unwrap();
    off.apply_once(&pc).unwrap();
    let undo = undoing(&off, original, off.read(&pc).unwrap());
    let undone = results(bench.run_operations(vec![undo]));
    let OperationResult::Done { outcome, .. } = &undone[0] else {
        panic!("{undone:?}");
    };
    assert!(outcome.changed);
    let left = entry("theirs");
    let live = left.read(&pc).unwrap();
    assert_eq!(left.compare(&live).unwrap(), crate::Comparison::Same);
}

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
    apply("scheduledTask", task.clone())
        .apply_once(&pc)
        .unwrap();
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
        let setting = apply(kind, value);
        let state = setting.read(&pc).unwrap();
        check(&undoing(&setting, state.clone(), state.clone())).unwrap();
        let good = serde_json::to_value(applying(&pc, service("a"))).unwrap();
        let before = bench.process.fake.world().clone();
        let halves = damaged(&state).into_iter().flat_map(|bad| {
            let as_original = undoing(&setting, bad.clone(), state.clone());
            [as_original, undoing(&setting, state.clone(), bad)]
        });
        for undo in halves {
            let undo = serde_json::to_value(undo).unwrap();
            let plan = json!({ "version": 1, "operations": [good, undo] });
            refused_raw(serve_raw(&bench, &plan));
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
        let refused = refusal(bench.run(vec![service("a"), operation]));
        assert!(refused.contains("another one"), "{refused}");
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
        .args(["/d", "/c", "mklink", "/J"])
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
        result: Box::new(OperationResult::Failed {
            error: "x".into(),
            record: applying(&FakePc::default().pc(), service("a"))
                .record()
                .clone(),
        }),
    };
    let accepted = Line::Accepted {
        sha256: "ab".into(),
    };
    let line = |line: &Line| serde_json::to_string(line).unwrap();
    let text = format!("{}\n{}\n{{\"line\":\"oper", line(&accepted), line(&done));
    let Answer::Ran(results) = parse_results(&text, "ab", 3).unwrap() else {
        panic!("refused")
    };
    assert!(matches!(results[0], OperationResult::Failed { .. }));
    assert_eq!(
        results[1..],
        [OperationResult::Unknown, OperationResult::Unknown]
    );
    assert!(parse_results(&text, "cd", 3).is_err());
    assert!(parse_results("", "ab", 3).is_err());
}

fn machine_values(names: &[&str]) -> Vec<Setting> {
    let value = |name: &&str| dword("HKLM\\SOFTWARE\\X", name);
    names.iter().map(value).collect()
}

#[test]
fn a_step_that_outlives_its_win_rebuild_ends_after_the_operation_that_it_is_at() {
    let bench = bench();
    let fake = &bench.process.fake;
    let pc = fake.pc();
    let script = json!({ "name": "s", "text": "x", "admin": true });
    let wanted = [
        machine_values(&["A"]),
        vec![apply("activationScript", script)],
        machine_values(&["B"]),
    ];
    let wanted = wanted.concat();
    let is_set = |at: usize| {
        let live = wanted[at].read(&pc).unwrap();
        wanted[at].compare(&live).unwrap() == crate::Comparison::Same
    };
    let operations = wanted.iter().map(|s| applying(&pc, s.clone())).collect();
    let root = bench.temp.path().join("other store");
    // It stands still before the script.
    let late = Outlived::start(fake, operations, &bench.turn, &root, 1)
        .unwrap()
        .unwrap();
    assert!(is_set(0));
    let folder = bench.turn.folder.clone();
    assert!(is_taken(&folder).unwrap());
    drop(bench.turn);
    assert!(!is_taken(&folder).unwrap());

    let _next = Turn::take(&folder, SILENT).unwrap();
    let said = RefCell::new(Vec::new());
    let say = |text: &str| {
        assert!(fake.world().scripts.is_empty());
        said.borrow_mut().push(text.to_string());
        late.go_on();
    };
    outlived::wait_in(&root, &pc.user_sid, &say).unwrap();
    assert_eq!(*said.borrow(), [WAITING]);
    assert_eq!(fake.world().scripts, ["x"]);
    assert!(!is_set(2));
    late.finish();
    assert!(!is_set(2));
    outlived::wait_in(&root, &pc.user_sid, SILENT).unwrap();
}

struct KeepsPlan(PathBuf, RefCell<Vec<String>>);

impl Launcher for KeepsPlan {
    fn launch(&self, args: &[String]) -> Result<Option<u32>> {
        std::fs::copy(Job::parse(args)?.plan, &self.0)?;
        *self.1.borrow_mut() = args.to_vec();
        bail!("killed while the prompt was open")
    }
}

#[test]
fn a_prompt_that_is_accepted_after_its_win_rebuild_ended_does_nothing() {
    let bench = bench();
    let pc = bench.process.fake.pc();
    let store = bench.process.store();
    let before = bench.process.fake.world().clone();
    let launcher = KeepsPlan(bench.temp.path().join("plan.json"), RefCell::default());
    let operations = vec![applying(&pc, service("a"))];
    run_with(&pc, operations, &bench.turn, &launcher, &store).unwrap_err();
    let mut job = Job::parse(&launcher.1.take()).unwrap();
    job.plan = launcher.0;
    let folder = bench.turn.folder.clone();
    drop(bench.turn);
    let accept = |job: &Job| {
        assert!(!serve_with(job, &store, &job.user, |_| Ok(pc)).unwrap());
        let text = store.read_results(&job.run, &job.user).unwrap();
        let reason = refused_raw(parse_results(&text, &job.sha256, 1).unwrap());
        assert!(reason.contains("has ended"), "{reason}");
    };
    // Another win-rebuild holds the same lock now, but under a name of its own.
    let _next = Turn::take(&folder, SILENT).unwrap();
    accept(&job);
    assert_eq!(*bench.process.fake.world(), before);
}

const STAND_IN: &str = "NIX_WIN_TEST_HOLDS_LOCKS_IN";

#[test]
fn stand_in_that_holds_both_locks() {
    let Some(folder) = std::env::var_os(STAND_IN).map(PathBuf::from) else {
        return;
    };
    let _turn = Turn::take(&folder.join("state"), SILENT).unwrap();
    let store = Store::of_user(folder.join("store"), &own_sid().unwrap());
    let _writer = store.lock_writer(&own_sid().unwrap()).unwrap();
    std::fs::write(folder.join("ready"), "").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(120));
}

#[test]
fn the_locks_of_a_process_that_was_killed_hold_nobody_up() {
    let temp = tempfile::tempdir().unwrap();
    let (state, root) = (temp.path().join("state"), temp.path().join("store"));
    let me = own_sid().unwrap();
    let process = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "elevate::tests::stand_in_that_holds_both_locks"])
        .env(STAND_IN, temp.path())
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let process = RefCell::new(process);
    while !temp.path().join("ready").exists() {
        assert!(process.borrow_mut().try_wait().unwrap().is_none());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(is_taken(&state).unwrap());
    let store = Store::of_user(root.clone(), &me);
    assert!(store.writer_is_at_work(&me, None).unwrap());
    let waits = std::cell::Cell::new(0);
    let kill = |_: &str| {
        waits.set(waits.get() + 1);
        process.borrow_mut().kill().unwrap();
        process.borrow_mut().wait().unwrap();
    };
    outlived::wait_in(&root, &me, &kill).unwrap();
    let _turn = Turn::take(&state, SILENT).unwrap();
    assert_eq!(waits.get(), 1);
    outlived::wait_in(&root, &me, SILENT).unwrap();
}

#[test]
fn a_step_whose_lock_another_program_keeps_gives_up_and_says_so() {
    let bench = bench();
    let me = own_sid().unwrap();
    drop(bench.process.store().lock_writer(&me).unwrap());
    let lock = std::fs::File::open(bench.process.root.join(format!("{me}.lock"))).unwrap();
    lock.lock_shared().unwrap();
    let before = bench.process.fake.world().clone();
    let refused = refusal(bench.run(vec![service("a")]));
    assert!(
        refused.contains("keeps") && refused.contains(".lock"),
        "{refused}"
    );
    assert_eq!(*bench.process.fake.world(), before);
    drop(lock);
    bench.results(vec![service("a")]);
}

#[test]
fn protected_places_are_refused() {
    let pc = FakePc::default().pc();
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
        let operation = applying(&pc, dword(&key, name));
        assert!(check(&operation).is_err(), "{key}\\{name}");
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
        check(&applying(&pc, dword(&key, name))).unwrap();
    }
}

#[test]
fn a_recorded_state_can_not_reach_anywhere_else() {
    let undo = |kind: &str, value: Value, original: Value| {
        check(&undoing(&apply(kind, value), original.clone(), original))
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
        state: "C:\\Users\\a b\\state".into(),
        turn: "0e".repeat(16),
    };
    assert_eq!(Job::parse(&job.to_args()).unwrap(), job);
    let line = command_line(job.to_args().into_iter()).unwrap();
    assert!(line.starts_with("\"--plan\" \"C:\\Users\\a b\\plan.json\" \"--sha256\""));
    assert!(command_line(["a\"b".to_string()].into_iter()).is_err());
    for (at, bad) in [
        (3, "ab"),
        (5, "..\\x"),
        (7, "S-1-5)(A;;FA;;;WD"),
        (11, "..\\x"),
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
            state: "C:\\none".into(),
            turn: "0e".repeat(16),
        };
        assert_eq!(serve(&args.to_args()), 2);
    }
    assert_eq!(serve(&[]), 2);
}
