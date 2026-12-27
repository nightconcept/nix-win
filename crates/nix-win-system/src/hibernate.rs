use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::Pc;
use crate::feature::on_off;
use crate::record::Record;
use crate::registry::{Key, LiveRegistry, Registry};
use crate::setting::{Comparison, Kind, Outcome};
use crate::tools::{Tools, succeeded};

pub trait Power: Send + Sync {
    fn can_hibernate(&self) -> Result<bool>;
    fn set_hibernate(&self, on: bool) -> Result<()>;
}

/// Whether the PC can hibernate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hibernate {
    pub enable: bool,
}

impl Kind for Hibernate {
    type State = bool;

    fn target(&self) -> String {
        "hibernation".into()
    }

    fn validate(&self) -> Result<()> {
        Ok(())
    }

    fn needs_admin(&self) -> bool {
        true
    }

    fn read(&self, pc: &Pc) -> Result<bool> {
        pc.power.can_hibernate()
    }

    fn compare(&self, live: &bool) -> Comparison {
        if *live == self.enable {
            return Comparison::Same;
        }
        Comparison::Differs(format!(
            "hibernation: {} -> {}",
            on_off(*live),
            on_off(self.enable)
        ))
    }

    fn write(&self, pc: &Pc, _: &bool) -> Result<Outcome> {
        pc.power.set_hibernate(self.enable)?;
        Ok(Outcome::changed())
    }

    fn put_back(&self, pc: &Pc, _: &bool, record: &Record<bool>) -> Result<Outcome> {
        pc.power.set_hibernate(record.original)?;
        Ok(Outcome::changed())
    }
}

pub struct LivePower {
    tools: Tools,
    registry: LiveRegistry,
}

impl LivePower {
    pub(crate) fn new(tools: Tools) -> Self {
        Self {
            tools,
            registry: LiveRegistry::new(),
        }
    }
}

impl Power for LivePower {
    fn can_hibernate(&self) -> Result<bool> {
        let key = Key::parse("HKLM\\SYSTEM\\CurrentControlSet\\Control\\Power")?;
        for name in ["HibernateEnabled", "HibernateEnabledDefault"] {
            if let Some(on) = self.registry.get(&key, name)?.and_then(|v| v.as_dword()) {
                return Ok(on != 0);
            }
        }
        Ok(true)
    }

    fn set_hibernate(&self, on: bool) -> Result<()> {
        let output = self
            .tools
            .run("powercfg.exe", &["/hibernate", on_off(on)])?;
        succeeded(&output, "powercfg")
    }
}
