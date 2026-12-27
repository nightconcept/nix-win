use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST,
    ERROR_SERVICE_NOT_ACTIVE,
};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
    ENUM_SERVICE_TYPE, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_HANDLE,
    SC_MANAGER_CONNECT, SERVICE_CHANGE_CONFIG, SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
    SERVICE_CONTROL_STOP, SERVICE_DELAYED_AUTO_START_INFO, SERVICE_ERROR, SERVICE_NO_CHANGE,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START, SERVICE_START_TYPE, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STOP, SERVICE_STOPPED, StartServiceW,
};
use windows::core::{HSTRING, PCWSTR};

use crate::Pc;
use crate::found::Found;
use crate::record::Record;
use crate::registry::{Key, LiveRegistry, RawValue, Registry};
use crate::setting::{Comparison, Kind, Outcome, Part, Undo};

/// When Windows starts a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StartType {
    Automatic,
    #[serde(alias = "automaticDelayedStart")]
    AutomaticDelayed,
    Manual,
    Disabled,
    /// A number Windows had for the service that no config can ask for. It is only put back.
    Other(u32),
}

impl StartType {
    fn from_numbers(start: u32, delayed: bool) -> Self {
        match start {
            2 if delayed => Self::AutomaticDelayed,
            2 => Self::Automatic,
            3 => Self::Manual,
            4 => Self::Disabled,
            other => Self::Other(other),
        }
    }

    fn name(self) -> String {
        match self {
            Self::Automatic => "automatic".into(),
            Self::AutomaticDelayed => "automatic-delayed".into(),
            Self::Manual => "manual".into(),
            Self::Disabled => "disabled".into(),
            Self::Other(number) => format!("start type {number}"),
        }
    }

    // Windows takes the delay in a second write, so one can be there in place of the other when
    // that was interrupted.
    fn is_automatic(self) -> bool {
        matches!(self, Self::Automatic | Self::AutomaticDelayed)
    }
}

pub trait Services: Send + Sync {
    /// `None` when the PC has no such service.
    fn start_type(&self, name: &str) -> Result<Option<StartType>>;
    /// Whether it is a program and not a driver. A missing service is no driver.
    fn is_program(&self, name: &str) -> Result<bool>;
    /// `None` when Windows doesn't tell this process.
    fn is_running(&self, name: &str) -> Result<Option<bool>>;
    fn set_start_type(&self, name: &str, start: StartType) -> Result<()>;
    /// Start or stop it, and wait until it has.
    fn set_running(&self, name: &str, running: bool) -> Result<()>;
}

/// How a service starts, and whether it should run now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Service {
    pub name: String,
    pub startup_type: StartType,
    /// `None` leaves a service running or stopped as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServiceState {
    pub startup_type: StartType,
    pub running: Running,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Running {
    Running,
    Stopped,
    /// Windows doesn't tell a normal process about every service.
    Unknown,
}

impl From<Option<bool>> for Running {
    fn from(running: Option<bool>) -> Self {
        match running {
            Some(true) => Self::Running,
            Some(false) => Self::Stopped,
            None => Self::Unknown,
        }
    }
}

fn describe(startup_type: StartType, running: Running) -> String {
    let running = match running {
        Running::Running => ", running",
        Running::Stopped => ", stopped",
        Running::Unknown => "",
    };
    format!("{}{running}", startup_type.name())
}

impl Service {
    fn wanted(&self, live: &ServiceState) -> ServiceState {
        ServiceState {
            startup_type: self.startup_type,
            running: self.running.map_or(live.running, |on| Some(on).into()),
        }
    }

    fn refuse_driver(&self, pc: &Pc) -> Result<()> {
        if !pc.services.is_program(&self.name)? {
            bail!(
                "{} is a driver; only the start type of services is changed",
                self.name
            );
        }
        Ok(())
    }

    // A service that is disabled before and after is on manual while it starts, because Windows
    // starts no disabled one.
    fn bring_to(&self, pc: &Pc, live: &ServiceState, target: &ServiceState) -> Result<Outcome> {
        self.refuse_driver(pc)?;
        let (services, name) = (&*pc.services, self.name.as_str());
        let starts = target.running == Running::Running && live.running != Running::Running;
        if starts && target.startup_type == StartType::Disabled {
            if live.startup_type == StartType::Disabled {
                services.set_start_type(name, StartType::Manual)?;
            }
            if let Err(error) = services.set_running(name, true) {
                services.set_start_type(name, live.startup_type)?;
                return Err(error);
            }
        }
        services.set_start_type(name, target.startup_type)?;
        if starts && target.startup_type != StartType::Disabled {
            services.set_running(name, true)?;
        }
        if target.running == Running::Stopped && live.running != Running::Stopped {
            services.set_running(name, false)?;
        }
        Ok(Outcome::changed())
    }
}

impl Kind for Service {
    /// Absent when this PC doesn't have the service.
    type State = Found<ServiceState>;

    fn target(&self) -> String {
        format!("service {}", self.name)
    }

    fn validate(&self) -> Result<()> {
        let name = &self.name;
        if name.is_empty()
            || name.len() > 256
            || name.contains(|c: char| c.is_control() || matches!(c, '\\' | '/'))
        {
            bail!("not a service name: {name:?}");
        }
        if let StartType::Other(number) = self.startup_type {
            bail!("service {name}: {number} isn't a start type");
        }
        if self.startup_type == StartType::Disabled && self.running == Some(true) {
            bail!("service {name} can't be disabled and running");
        }
        Ok(())
    }

    fn needs_admin(&self) -> bool {
        true
    }

    fn read(&self, pc: &Pc) -> Result<Self::State> {
        let Some(startup_type) = pc.services.start_type(&self.name)? else {
            return Ok(Found(None));
        };
        Ok(Found(Some(ServiceState {
            startup_type,
            running: pc.services.is_running(&self.name)?.into(),
        })))
    }

    fn check_write(&self, pc: &Pc) -> Result<()> {
        self.refuse_driver(pc)
    }

    fn merge(
        &self,
        record: &Record<Self::State>,
        before: &Self::State,
        after: &Self::State,
    ) -> (Self::State, Self::State) {
        let (Some(first), Some(_)) = (&record.original.0, &record.applied.0) else {
            return record.merged(before, after);
        };
        let (Some(before), Some(after)) = (&before.0, &after.0) else {
            return record.merged(before, after);
        };
        let record = record.part(|state| state.0.clone().unwrap_or_else(|| first.clone()));
        let (type_first, type_last) = record
            .part(|state| state.startup_type)
            .merged(&before.startup_type, &after.startup_type);
        let (running_first, running_last) = record
            .part(|state| state.running)
            .merged(&before.running, &after.running);
        let state = |startup_type, running| {
            Found(Some(ServiceState {
                startup_type,
                running,
            }))
        };
        (
            state(type_first, running_first),
            state(type_last, running_last),
        )
    }

    fn compare(&self, live: &Self::State) -> Comparison {
        let Some(live) = &live.0 else {
            return Comparison::NotHere(format!("this PC has no service {}", self.name));
        };
        if *live == self.wanted(live) {
            return Comparison::Same;
        }
        let shown = |running| self.running.map_or(Running::Unknown, |_| running);
        Comparison::Differs(format!(
            "service {}: {} -> {}",
            self.name,
            describe(live.startup_type, shown(live.running)),
            describe(self.startup_type, self.running.into())
        ))
    }

    fn write(&self, pc: &Pc, live: &Self::State) -> Result<Outcome> {
        match &live.0 {
            Some(live) => self.bring_to(pc, live, &self.wanted(live)),
            None => Ok(Outcome::default()),
        }
    }

    fn plan_undo(&self, live: &Self::State, record: &Record<Self::State>) -> Undo {
        let start = plan_start(live, record);
        let (original, applied) = (&record.original, &record.applied);
        let (Some(now), Some(first), Some(last)) = (&live.0, &original.0, &applied.0) else {
            return start;
        };
        let running = match now.running {
            // An administrator can tell, so it is for the elevated step to decide.
            Running::Unknown if first.running != last.running => Undo::PutBack,
            running if running == running_after_undo(now, first, last, &start) => Undo::Nothing,
            _ => Undo::PutBack,
        };
        Undo::of_parts([start, running])
    }

    // A service starts and stops by itself, so only the start type can be a hand edit.
    fn parts(&self, live: &Self::State, record: &Record<Self::State>) -> Vec<Part> {
        let undo = plan_start(live, record);
        let is_same = |live: &ServiceState| live.startup_type == self.startup_type;
        vec![Part {
            place: self.key(),
            name: format!("the start type of {}", self.target()),
            is_edited: Undo::of(&start_of(live), &record.part(start_of)) == Undo::ChangedByHand,
            undo,
            is_ours: record.is_ours(),
            is_wanted: Some(live.0.as_ref().is_none_or(is_same)),
        }]
    }

    // Whether it runs is no part: it is no reason to call the start type another one.
    fn copy_parts(&self, from: &Self::State, to: &mut Self::State, _: &[String]) {
        match (&from.0, &mut to.0) {
            (Some(from), Some(to)) => to.startup_type = from.startup_type,
            _ => *to = from.clone(),
        }
    }

    fn after_lost_undo(&self, live: &Self::State, record: &Record<Self::State>) -> Self::State {
        let mut left = record.applied.clone();
        if let (Some(left), Some(now), Some(first)) = (&mut left.0, &live.0, &record.original.0) {
            let (is, original) = (now.startup_type, first.startup_type);
            let is_delayed_next = is.is_automatic() && original.is_automatic();
            let was_to_start = is == StartType::Manual
                && original == StartType::Disabled
                && first.running == Running::Running;
            if is_delayed_next || was_to_start {
                left.startup_type = is;
            }
        }
        left
    }

    fn tells_each_part(&self) -> bool {
        true
    }

    fn after_lost_apply(&self, applied: &Self::State, live: &Self::State) -> Self::State {
        let (Some(last), Some(now)) = (&applied.0, &live.0) else {
            return applied.clone();
        };
        let (is, was, wanted) = (now.startup_type, last.startup_type, self.startup_type);
        let is_midway = is.is_automatic() && wanted.is_automatic();
        Found(Some(ServiceState {
            startup_type: if is == was || is_midway { is } else { wanted },
            running: match self.running.map(|on| Running::from(Some(on))) {
                Some(running) if running == now.running => running,
                _ => last.running,
            },
        }))
    }

    fn put_back(
        &self,
        pc: &Pc,
        live: &Self::State,
        record: &Record<Self::State>,
    ) -> Result<Outcome> {
        let (original, applied) = (&record.original, &record.applied);
        let (Some(live), Some(original), Some(applied)) = (&live.0, &original.0, &applied.0) else {
            return Ok(Outcome::default());
        };
        let start = plan_start(&Found(Some(live.clone())), record);
        let target = ServiceState {
            startup_type: match start {
                Undo::PutBack => original.startup_type,
                _ => live.startup_type,
            },
            running: running_after_undo(live, original, applied, &start),
        };
        self.bring_to(pc, live, &target)
    }
}

fn start_of(state: &Found<ServiceState>) -> Option<StartType> {
    state.0.as_ref().map(|state| state.startup_type)
}

fn plan_start(live: &Found<ServiceState>, record: &Record<Found<ServiceState>>) -> Undo {
    let record = record.part(start_of);
    Undo::of(&start_of(live), &record).unless_untouched(&record)
}

// One that started or stopped since is no hand edit and stays as it is. So does one that someone
// disabled.
fn running_after_undo(
    live: &ServiceState,
    original: &ServiceState,
    applied: &ServiceState,
    start: &Undo,
) -> Running {
    let is_off = *start == Undo::ChangedByHand && live.startup_type == StartType::Disabled;
    if live.running == applied.running && original.running != Running::Unknown && !is_off {
        original.running
    } else {
        live.running
    }
}

/// The services of this PC. Start types are read from the registry, because some services don't
/// let a normal process ask.
#[derive(Default)]
pub struct LiveServices(LiveRegistry);

struct Open(SC_HANDLE);

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: the handle was opened by this module and is closed only here.
        let _ = unsafe { CloseServiceHandle(self.0) };
    }
}

fn open(name: &str, access: u32) -> Result<Open> {
    // SAFETY: the name outlives the calls, and each handle is closed once.
    unsafe {
        let manager = Open(OpenSCManagerW(None, None, SC_MANAGER_CONNECT)?);
        OpenServiceW(manager.0, &HSTRING::from(name), access).map(Open)
    }
    .with_context(|| format!("open the service {name}"))
}

fn state(service: &Open) -> Result<SERVICE_STATUS_CURRENT_STATE> {
    let mut status = SERVICE_STATUS::default();
    // SAFETY: `status` outlives the call.
    unsafe { QueryServiceStatus(service.0, &mut status) }?;
    Ok(status.dwCurrentState)
}

fn key(name: &str) -> Result<Key> {
    Key::parse(&format!(
        "HKLM\\SYSTEM\\CurrentControlSet\\Services\\{name}"
    ))
}

impl LiveServices {
    fn number(&self, name: &str, value: &str) -> Result<Option<u32>> {
        let found = self.0.get(&key(name)?, value)?;
        Ok(found.and_then(|value| value.as_dword()))
    }
}

impl Services for LiveServices {
    fn start_type(&self, name: &str) -> Result<Option<StartType>> {
        let Some(start) = self.number(name, "Start")? else {
            return Ok(None);
        };
        let delayed = self.number(name, "DelayedAutostart")? == Some(1);
        Ok(Some(StartType::from_numbers(start, delayed)))
    }

    fn is_program(&self, name: &str) -> Result<bool> {
        Ok(self
            .number(name, "Type")?
            .is_none_or(|kind| kind & 0x30 != 0 && kind & 0x0F == 0))
    }

    fn is_running(&self, name: &str) -> Result<Option<bool>> {
        // The registry can name a service that was deleted since Windows started.
        let untold = [ERROR_ACCESS_DENIED, ERROR_SERVICE_DOES_NOT_EXIST];
        let service = match open(name, SERVICE_QUERY_STATUS) {
            Ok(service) => service,
            Err(e) => {
                let code = e.downcast_ref::<windows::core::Error>().map(|e| e.code());
                return match untold.iter().any(|u| Some(u.to_hresult()) == code) {
                    true => Ok(None),
                    false => Err(e),
                };
            }
        };
        Ok(Some(state(&service)? != SERVICE_STOPPED))
    }

    fn set_start_type(&self, name: &str, start: StartType) -> Result<()> {
        let number = match start {
            StartType::Automatic | StartType::AutomaticDelayed => 2,
            StartType::Manual => 3,
            StartType::Disabled => 4,
            StartType::Other(number) => {
                return self.0.set(&key(name)?, "Start", &RawValue::dword(number));
            }
        };
        let service = open(name, SERVICE_CHANGE_CONFIG)?;
        // SAFETY: a null string or SERVICE_NO_CHANGE leaves that part of the service as it is, and
        // `delayed` outlives the call.
        unsafe {
            ChangeServiceConfigW(
                service.0,
                ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
                SERVICE_START_TYPE(number),
                SERVICE_ERROR(SERVICE_NO_CHANGE),
                PCWSTR::null(),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
            )
            .with_context(|| format!("change how {name} starts"))?;
            if number == 2 {
                let delayed = SERVICE_DELAYED_AUTO_START_INFO {
                    fDelayedAutostart: (start == StartType::AutomaticDelayed).into(),
                };
                ChangeServiceConfig2W(
                    service.0,
                    SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
                    Some((&raw const delayed).cast()),
                )
                .with_context(|| format!("change the delayed start of {name}"))?;
            }
        }
        Ok(())
    }

    fn set_running(&self, name: &str, running: bool) -> Result<()> {
        let (access, goal) = if running {
            (SERVICE_START, SERVICE_RUNNING)
        } else {
            (SERVICE_STOP, SERVICE_STOPPED)
        };
        let service = open(name, access | SERVICE_QUERY_STATUS)?;
        let mut status = SERVICE_STATUS::default();
        // SAFETY: `status` outlives the call.
        let asked = unsafe {
            if running {
                StartServiceW(service.0, None)
            } else {
                ControlService(service.0, SERVICE_CONTROL_STOP, &mut status)
            }
        };
        let already = [ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_NOT_ACTIVE];
        match asked {
            Err(e) if !already.iter().any(|a| a.to_hresult() == e.code()) => {
                return Err(e).with_context(|| format!("start or stop {name}"));
            }
            _ => {}
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        while state(&service)? != goal {
            if Instant::now() > deadline {
                bail!("{name} didn't start or stop within a minute");
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{FakePc, FakeService};

    fn service(name: &str, startup_type: StartType, running: Option<bool>) -> Service {
        Service {
            name: name.into(),
            startup_type,
            running,
        }
    }

    #[test]
    fn a_service_that_is_not_here_is_reported_and_no_error() {
        let fake = FakePc::default();
        let wanted = service("Nope", StartType::Disabled, None);
        let live = wanted.read(&fake.pc()).unwrap();
        assert_eq!(
            wanted.compare(&live),
            Comparison::NotHere("this PC has no service Nope".into())
        );
        let done = wanted.apply_once(&fake.pc()).unwrap();
        assert!(!done.changed);
        assert_eq!(done.notes, ["this PC has no service Nope"]);
    }

    #[test]
    fn a_driver_is_refused() {
        let fake = FakePc::default();
        let driver = FakeService {
            startup_type: StartType::Other(0),
            running: true,
            driver: true,
        };
        fake.world().services.insert("disk".into(), driver);
        let wanted = service("disk", StartType::Disabled, None);
        assert!(wanted.apply_once(&fake.pc()).is_err());
        assert_eq!(
            fake.world().services["disk"].startup_type,
            StartType::Other(0)
        );
    }

    #[test]
    fn a_disabled_service_is_started_and_stopped_again() {
        let fake = FakePc::default();
        let stopped = FakeService {
            startup_type: StartType::Disabled,
            running: false,
            driver: false,
        };
        fake.world().services.insert("x".into(), stopped);
        let before = fake.world().clone();
        let wanted = service("X", StartType::Automatic, Some(true));
        let mut record = wanted.record(&fake.pc(), None).unwrap();
        wanted.apply(&fake.pc(), &mut record).unwrap();
        assert!(fake.world().services["x"].running);
        wanted.undo(&fake.pc(), &mut record).unwrap();
        assert_eq!(*fake.world(), before);
    }

    #[test]
    fn a_service_that_stopped_by_itself_is_no_hand_edit() {
        let fake = FakePc::default();
        let running = FakeService {
            startup_type: StartType::Automatic,
            running: true,
            driver: false,
        };
        fake.world().services.insert("x".into(), running);
        let wanted = service("x", StartType::Manual, None);
        let mut record = wanted.record(&fake.pc(), None).unwrap();
        wanted.apply(&fake.pc(), &mut record).unwrap();
        fake.world().services.get_mut("x").unwrap().running = false;
        let undone = wanted.undo(&fake.pc(), &mut record).unwrap();
        assert!(undone.changed && undone.changed_by_hand.is_none());
        let left = fake.world().services["x"].clone();
        assert_eq!(left.startup_type, StartType::Automatic);
        assert!(!left.running);
    }

    #[test]
    fn both_spellings_of_a_delayed_start_are_read() {
        for text in ["automatic-delayed", "automaticDelayedStart"] {
            let json = format!(r#"{{"name":"x","startupType":"{text}"}}"#);
            let read: Service = serde_json::from_str(&json).unwrap();
            assert_eq!(read.startup_type, StartType::AutomaticDelayed);
        }
    }

    #[test]
    fn bad_services_are_refused() {
        for wanted in [
            service("", StartType::Manual, None),
            service("a\\b", StartType::Manual, None),
            service("a", StartType::Other(1), None),
            service("a", StartType::Disabled, Some(true)),
        ] {
            assert!(wanted.validate().is_err(), "{wanted:?}");
        }
        assert!(
            service("AMD External Events Utility", StartType::Manual, None)
                .validate()
                .is_ok()
        );
    }
}
