//! Compares this PC with the settings Yuki applied to it, those of its `tweaks.lua` and of the
//! dotfiles' `system.lua`, `startup.lua` and `desktop.lua`. It only calls `read` and `compare`.

use std::collections::BTreeMap;
use std::path::Path;

use nix_win_system::elevate::{self, Operation};
use nix_win_system::{Comparison, FileManager, Pc, Pin, Setting, Taskbar};
use serde_json::{Value, json};

const CV: &str = "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion";
const HKLM_CV: &str = "HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion";
const POLICIES: &str = "HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows";
const INK: &str = "HKCU\\Software\\Microsoft\\InputPersonalization";
const SENSOR: &str = "HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Sensor\\Overrides\\\
                      {BFA794E4-F964-4FDB-90F6-51056BFE4B44}";
const MENU: &str =
    "HKCU\\Software\\Classes\\CLSID\\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}\\InprocServer32";

fn registry() -> Vec<(String, &'static str, Value)> {
    let cv = |below: &str| format!("{CV}\\{below}");
    let machine = |below: &str| format!("{HKLM_CV}\\{below}");
    let policy = |below: &str| format!("{POLICIES}\\{below}");
    let ads = || cv("ContentDeliveryManager");
    let advanced = || cv("Explorer\\Advanced");
    let siuf = || "HKCU\\Software\\Microsoft\\Siuf\\Rules".to_string();
    let uac = || machine("Policies\\System");
    vec![
        (cv("AdvertisingInfo"), "Enabled", json!(0)),
        (
            cv("Privacy"),
            "TailoredExperiencesWithDiagnosticDataEnabled",
            json!(0),
        ),
        (
            "HKCU\\Software\\Microsoft\\Speech_OneCore\\Settings\\OnlineSpeechPrivacy".into(),
            "HasAccepted",
            json!(0),
        ),
        (
            "HKCU\\Software\\Microsoft\\Input\\TIPC".into(),
            "Enabled",
            json!(0),
        ),
        (INK.into(), "RestrictImplicitInkCollection", json!(1)),
        (INK.into(), "RestrictImplicitTextCollection", json!(1)),
        (
            format!("{INK}\\TrainedDataStore"),
            "HarvestContacts",
            json!(0),
        ),
        (
            "HKCU\\Software\\Microsoft\\Personalization\\Settings".into(),
            "AcceptedPrivacyPolicy",
            json!(0),
        ),
        (
            machine("Policies\\DataCollection"),
            "AllowTelemetry",
            json!(0),
        ),
        (advanced(), "Start_TrackProgs", json!(0)),
        (policy("System"), "PublishUserActivities", json!(0)),
        (siuf(), "NumberOfSIUFInPeriod", json!(0)),
        (siuf(), "PeriodInNanoSeconds", json!({ "type": "absent" })),
        (
            "HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows Defender\\Spynet".into(),
            "SubmitSamplesConsent",
            json!(2),
        ),
        (policy("System"), "EnableActivityFeed", json!(1)),
        (policy("System"), "UploadUserActivities", json!(0)),
        (
            machine("CapabilityAccessManager\\ConsentStore\\location"),
            "Value",
            json!("Deny"),
        ),
        (SENSOR.into(), "SensorPermissionState", json!(0)),
        ("HKLM\\SYSTEM\\Maps".into(), "AutoUpdateEnabled", json!(0)),
        (
            "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Power".into(),
            "HibernateEnabled",
            json!(0),
        ),
        (
            machine("Explorer\\FlyoutMenuSettings"),
            "ShowHibernateOption",
            json!(0),
        ),
        (
            cv("StorageSense\\Parameters\\StoragePolicy"),
            "01",
            json!(0),
        ),
        (MENU.into(), "", json!("")),
        (
            "HKCU\\System\\GameConfigStore".into(),
            "GameDVR_Enabled",
            json!(0),
        ),
        (policy("GameDVR"), "AllowGameDVR", json!(0)),
        (uac(), "ConsentPromptBehaviorAdmin", json!(0)),
        (uac(), "PromptOnSecureDesktop", json!(0)),
        (uac(), "EnableLUA", json!(1)),
        (cv("Search"), "BingSearchEnabled", json!(0)),
        (policy("Explorer"), "DisableSearchBoxSuggestions", json!(1)),
        (policy("WindowsCopilot"), "TurnOffWindowsCopilot", json!(1)),
        (advanced(), "ShowCopilotButton", json!(0)),
        (policy("WindowsAI"), "DisableAIDataAnalysis", json!(1)),
        (policy("WindowsAI"), "AllowRecallEnablement", json!(0)),
        (ads(), "SystemPaneSuggestionsEnabled", json!(0)),
        (ads(), "SubscribedContent-338388Enabled", json!(0)),
        (ads(), "SubscribedContent-338389Enabled", json!(0)),
        (ads(), "SilentInstalledAppsEnabled", json!(0)),
        (ads(), "SoftLandingEnabled", json!(0)),
        (advanced(), "Start_IrisRecommendations", json!(0)),
        (advanced(), "Start_AccountNotifications", json!(0)),
        (
            policy("CloudContent"),
            "DisableWindowsConsumerFeatures",
            json!(1),
        ),
    ]
}

const SERVICES: &[(&str, &str)] = &[
    ("DiagTrack", "disabled"),
    ("WerSvc", "disabled"),
    ("lfsvc", "disabled"),
    ("CscService", "disabled"),
    ("MapsBroker", "manual"),
    ("StorSvc", "manual"),
    ("SharedAccess", "disabled"),
    ("CtxsDPS", "manual"),
    ("CWAUpdaterService", "manual"),
    ("ZoomCptServiceForVDIPluginMgmt", "manual"),
    ("AUEPLauncher", "disabled"),
    ("LGHUBUpdaterService", "manual"),
    ("nordvpn-service", "manual"),
    ("NordUpdaterService", "manual"),
];

const APPS: &[&str] = &[
    "Microsoft.Copilot",
    "Clipchamp.Clipchamp",
    "Microsoft.BingNews",
    "Microsoft.BingWeather",
    "Microsoft.BingSearch",
    "Microsoft.GetHelp",
    "Microsoft.Getstarted",
    "Microsoft.MicrosoftOfficeHub",
    "Microsoft.MicrosoftSolitaireCollection",
    "Microsoft.MicrosoftStickyNotes",
    "Microsoft.OutlookForWindows",
    "Microsoft.People",
    "Microsoft.PowerAutomateDesktop",
    "Microsoft.Todos",
    "Microsoft.WindowsFeedbackHub",
    "Microsoft.WindowsMaps",
    "Microsoft.ZuneMusic",
    "Microsoft.YourPhone",
    "MicrosoftWindows.CrossDevice",
    "MSTeams",
];

const STARTUP_OFF: &[(&str, &str)] = &[
    ("Steam", "hkcu"),
    ("EADM", "hkcu"),
    ("RiotClient", "hkcu"),
    ("com.overwolf.curseforge", "hkcu"),
    ("InstallHelper", "hklm32"),
    ("AnalyticsSrv", "hklm32"),
    ("ConnectionCenter", "hklm32"),
    ("Redirector", "hklm32"),
    ("CtxsDPS", "hklm32"),
    ("AMDNoiseSuppression", "hkcu"),
    ("StartAUEP", "hklm"),
    (
        "MicrosoftEdgeAutoLaunch_5F60DA7BCEEB13A141FAB5B1FBBDC1E2",
        "hkcu",
    ),
    ("Teams", "hkcu"),
    ("Adobe CCXProcess", "hklm32"),
    ("deviceTRUST Client User", "hklm"),
    ("LGHUB", "hkcu"),
];

const ARKE_LINK: &str = "Microsoft\\Windows\\Start Menu\\Programs\\Yuki Apps\\Arke.lnk";

fn settings(pc: &Pc, profile: &str, roaming: &str) -> Vec<Setting> {
    let apps = format!("{profile}\\.yuki\\apps\\arke\\current");
    let arke = format!("{apps}\\arke.exe");
    let mut wanted: Vec<(&str, Value)> = Vec::new();
    for (key, name, value) in registry() {
        wanted.push((
            "registry",
            json!({ "key": key, "name": name, "value": value }),
        ));
    }
    for (name, startup_type) in SERVICES {
        wanted.push((
            "service",
            json!({ "name": name, "startupType": startup_type }),
        ));
    }
    for name in [
        "Microsoft-Windows-Subsystem-Linux",
        "VirtualMachinePlatform",
    ] {
        wanted.push(("optionalFeature", json!({ "name": name, "enable": true })));
    }
    wanted.push((
        "scheduledTask",
        json!({ "path": "\\StartDVR", "enable": false }),
    ));
    wanted.push(("hibernate", json!({ "enable": false })));
    for name in APPS {
        wanted.push(("removeApp", json!({ "name": name })));
    }
    for (name, from) in STARTUP_OFF {
        wanted.push((
            "startup",
            json!({ "name": name, "from": from, "enable": false }),
        ));
    }
    let command = format!("\"{arke}\" --background");
    wanted.push(("startup", json!({ "name": "Arke", "command": command })));
    wanted.push(("fileManager", json!({ "program": arke })));
    let link = json!({
        "target": arke,
        "workingDirectory": apps,
        "appId": "Koimsurai.Arke.7c2e6790a9f90911",
    });
    let path = format!("{roaming}\\{ARKE_LINK}");
    wanted.push(("shortcut", json!({ "path": path, "link": link })));
    wanted
        .into_iter()
        .map(|(kind, value)| {
            serde_json::from_value::<Setting>(json!({ "kind": kind, "value": value })).unwrap()
        })
        .flat_map(|setting| setting.parts(pc).unwrap())
        .collect()
}

fn pin_lines(layout: &str) -> Vec<&str> {
    let lines = layout.lines().map(str::trim);
    lines
        .filter(|line| line.starts_with("<taskbar:D"))
        .collect()
}

#[test]
#[ignore = "reads the settings of this PC; run it with `just smoke`"]
fn this_pc_already_has_what_yuki_applied() {
    let profile = std::env::var("USERPROFILE").unwrap();
    let roaming = std::env::var("APPDATA").unwrap();
    let mut pc = Pc::live().unwrap();
    pc.folders.taskbar = Path::new(&profile).join(".yuki\\taskbar");
    let mut differences: BTreeMap<String, String> = BTreeMap::new();
    let mut unreadable = Vec::new();
    let mut total = 0;
    for setting in settings(&pc, &profile, &roaming) {
        setting.validate().unwrap();
        if setting.needs_admin() {
            let record = setting.record(&pc, None).unwrap();
            let found = setting.read(&pc).unwrap();
            let setting = setting.clone();
            elevate::check(&Operation::Apply {
                setting,
                record,
                found,
            })
            .unwrap();
        }
        total += 1;
        match setting.read(&pc).and_then(|live| setting.compare(&live)) {
            Ok(Comparison::Same) => {}
            Ok(Comparison::NotHere(why)) => {
                differences.insert(setting.target(), format!("not here: {why}"));
            }
            Ok(Comparison::Differs(how) | Comparison::Runs(how)) => {
                differences.insert(setting.target(), how);
            }
            Err(error) => unreadable.push(format!("{}: {error:#}", setting.target())),
        }
    }

    // The path of the layout file and its first comment are Yuki's own, so only the pins compare.
    let folder = &pc.folders.taskbar;
    let taskbar = Taskbar {
        pins: vec![
            Pin {
                target: "308046B0AF4A39CB".into(),
                generation: 1,
            },
            Pin {
                target: format!("%APPDATA%\\{ARKE_LINK}"),
                generation: 2,
            },
        ],
    };
    let layout = std::fs::read_to_string(folder.join("LayoutModification.xml")).unwrap();
    total += 1;
    if pin_lines(&layout) != pin_lines(&taskbar.render(folder)) {
        differences.insert("the taskbar pins".into(), "the layout names others".into());
    }
    for value in Taskbar::policy(&pc).unwrap() {
        let setting = Setting::Registry(value);
        total += 1;
        match setting.compare(&setting.read(&pc).unwrap()).unwrap() {
            Comparison::Same => {}
            other => {
                differences.insert(setting.target(), format!("{other:?}"));
            }
        }
    }

    println!(
        "{} of {total} settings match",
        total - differences.len() - unreadable.len()
    );
    for (target, how) in &differences {
        println!("differs: {target}: {how}");
    }
    assert!(unreadable.is_empty(), "{unreadable:#?}");
}

#[test]
#[ignore = "reads the settings of this PC; run it with `just smoke`"]
fn folders_of_this_pc_open_in_a_program_that_is_there() {
    let manager = FileManager {
        program: "C:\\nix-win-none.exe".into(),
    };
    let pc = Pc::live().unwrap();
    assert!(!manager.opens_nothing(&pc).unwrap());
    assert!(manager.missing_program(&pc).unwrap().is_some());
}

#[test]
#[ignore = "reads the folders of this PC; run it with `just smoke`"]
fn the_start_menu_of_this_pc_is_where_it_is_unless_someone_moves_it() {
    let folders = Pc::live().unwrap().folders;
    assert!(folders.programs.is_dir(), "{folders:?}");
    assert_eq!(folders.programs, folders.usual_programs);
}
