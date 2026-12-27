use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_NOT_ACTIVE};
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
use crate::registry::{Key, LiveRegistry, RawValue, Registry};
use crate::setting::{Comparison, Kind, Outcome};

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
}

pub trait Services: Send + Sync {
    /// `None` when the PC has no such service.
    fn start_type(&self, name: &str) -> Result<Option<StartType>>;
    /// Whether it is a program and not a driver. A missing service is no driver.
    fn is_program(&self, name: &str) -> Result<bool>;
    fn is_running(&self, name: &str) -> Result<bool>;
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
    /// Only recorded for a setting that names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub running: Option<bool>,
}

impl ServiceState {
    fn describe(&self) -> String {
        let running = match self.running {
            Some(true) => ", running",
            Some(false) => ", stopped",
            None => "",
        };
        format!("{}{running}", self.startup_type.name())
    }
}

impl Service {
    fn wanted(&self) -> ServiceState {
        ServiceState {
            startup_type: self.startup_type,
            running: self.running,
        }
    }

    fn bring_to(&self, pc: &Pc, live: &ServiceState, target: &ServiceState) -> Result<Outcome> {
        let (services, name) = (&*pc.services, self.name.as_str());
        if !services.is_program(name)? {
            bail!("{name} is a driver; only the start type of services is changed");
        }
        let start = target.running == Some(true) && live.running == Some(false);
        if start {
            // Windows doesn't start a disabled service.
            if live.startup_type == StartType::Disabled {
                services.set_start_type(name, StartType::Manual)?;
            }
            services.set_running(name, true)?;
        }
        services.set_start_type(name, target.startup_type)?;
        if target.running == Some(false) && live.running == Some(true) {
            services.set_running(name, false)?;
        }
        Ok(Outcome::changed())
    }
}

impl Kind for Service {
    type State = Option<ServiceState>;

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
            return Ok(None);
        };
        let running = match self.running {
            Some(_) => Some(pc.services.is_running(&self.name)?),
            None => None,
        };
        Ok(Some(ServiceState {
            startup_type,
            running,
        }))
    }

    fn compare(&self, live: &Self::State) -> Comparison {
        let wanted = self.wanted();
        match live {
            None => Comparison::NotHere(format!("this PC has no service {}", self.name)),
            Some(live) if *live == wanted => Comparison::Same,
            Some(live) => Comparison::Differs(format!(
                "service {}: {} -> {}",
                self.name,
                live.describe(),
                wanted.describe()
            )),
        }
    }

    fn write(&self, pc: &Pc, live: &Self::State) -> Result<Outcome> {
        match live {
            Some(live) => self.bring_to(pc, live, &self.wanted()),
            None => Ok(Outcome::default()),
        }
    }

    fn put_back(&self, pc: &Pc, live: &Self::State, original: &Self::State) -> Result<Outcome> {
        match (live, original) {
            (Some(live), Some(original)) => self.bring_to(pc, live, original),
            (None, _) => Ok(Outcome::note(format!(
                "this PC no longer has the service {}",
                self.name
            ))),
            (Some(_), None) => Ok(Outcome::note(format!(
                "the service {} was installed since; left as it is",
                self.name
            ))),
        }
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

    fn is_running(&self, name: &str) -> Result<bool> {
        Ok(state(&open(name, SERVICE_QUERY_STATUS)?)? != SERVICE_STOPPED)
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
        let done = wanted.apply(&fake.pc()).unwrap();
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
        assert!(wanted.apply(&fake.pc()).is_err());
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
        let original = wanted.read(&fake.pc()).unwrap();
        wanted.apply(&fake.pc()).unwrap();
        assert!(fake.world().services["x"].running);
        wanted.undo(&fake.pc(), &original).unwrap();
        assert_eq!(*fake.world(), before);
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
