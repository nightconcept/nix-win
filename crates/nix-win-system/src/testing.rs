//! A PC in memory, for tests that must not touch the real one.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;

use crate::Pc;
use crate::registry::{Key, Listing, RawValue, Registry};

/// What the PC holds. Two equal worlds are the same PC.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct World {
    /// Keys and value names in lower case. The names as written are kept beside the data.
    pub registry: BTreeMap<String, BTreeMap<String, (String, RawValue)>>,
}

/// A handle to a [`World`]. Its copies share the world.
#[derive(Debug, Clone, Default)]
pub struct FakePc(Arc<Mutex<World>>);

impl FakePc {
    pub fn world(&self) -> MutexGuard<'_, World> {
        self.0.lock().unwrap()
    }

    /// The PC to hand to the settings.
    pub fn pc(&self) -> Pc {
        Pc {
            registry: Box::new(self.clone()),
        }
    }
}

fn id(key: &Key) -> String {
    key.to_string().to_lowercase()
}

impl Registry for FakePc {
    fn get(&self, key: &Key, name: &str) -> Result<Option<RawValue>> {
        let world = self.world();
        let found = world
            .registry
            .get(&id(key))
            .and_then(|values| values.get(&name.to_lowercase()));
        Ok(found.map(|(_, value)| value.clone()))
    }

    fn set(&self, key: &Key, name: &str, value: &RawValue) -> Result<()> {
        let mut world = self.world();
        for made in key.chain() {
            world.registry.entry(id(&made)).or_default();
        }
        world
            .registry
            .entry(id(key))
            .or_default()
            .insert(name.to_lowercase(), (name.to_string(), value.clone()));
        Ok(())
    }

    fn delete_value(&self, key: &Key, name: &str) -> Result<()> {
        if let Some(values) = self.world().registry.get_mut(&id(key)) {
            values.remove(&name.to_lowercase());
        }
        Ok(())
    }

    fn key_exists(&self, key: &Key) -> Result<bool> {
        Ok(self.world().registry.contains_key(&id(key)))
    }

    fn delete_key_if_empty(&self, key: &Key) -> Result<()> {
        let mut world = self.world();
        let below = format!("{}\\", id(key));
        let has_keys = world.registry.keys().any(|other| other.starts_with(&below));
        let has_values = world.registry.get(&id(key)).is_some_and(|v| !v.is_empty());
        if !has_keys && !has_values {
            world.registry.remove(&id(key));
        }
        Ok(())
    }

    fn list(&self, key: &Key) -> Result<Option<Listing>> {
        let world = self.world();
        let Some(values) = world.registry.get(&id(key)) else {
            return Ok(None);
        };
        let below = format!("{}\\", id(key));
        Ok(Some(Listing {
            values: values.values().cloned().collect(),
            keys: world
                .registry
                .keys()
                .filter_map(|other| other.strip_prefix(&below))
                .filter(|rest| !rest.contains('\\'))
                .map(str::to_string)
                .collect(),
        }))
    }
}

/// Repeatable random numbers (xorshift64*), so that a failing case can be run again.
pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % end
    }

    pub fn chance(&mut self) -> bool {
        self.below(2) == 0
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    pub fn bytes(&mut self, most: usize) -> Vec<u8> {
        let length = self.below(most + 1);
        (0..length).map(|_| self.below(256) as u8).collect()
    }

    /// Any type and bytes, also types Windows doesn't define and bytes that don't fit the type.
    pub fn raw_value(&mut self) -> RawValue {
        const KINDS: [u32; 15] = [
            0,
            1,
            2,
            3,
            4,
            5,
            6,
            7,
            8,
            9,
            10,
            11,
            12,
            0x4242,
            0xFFFF_0012,
        ];
        RawValue {
            kind: *self.pick(&KINDS),
            bytes: self.bytes(40),
        }
    }
}
