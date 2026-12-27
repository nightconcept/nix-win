use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Stage {
    Closed,
    /// Saved right before an apply that hasn't told its end.
    Open,
    /// Saved right before an undo that hasn't told its end.
    Undoing,
    /// An apply ended without a word, and the PC differs from the original since.
    Unclear,
}

/// What `undo` needs to know about a setting. Only this crate makes and changes one; a generation
/// keeps it as JSON.
///
/// It tells for each part of a setting, such as one registry value of several, what was there
/// before nix-win first wrote it and what nix-win last left there. The two are equal for a part
/// that nix-win never wrote, whatever other programs do to it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Record<S = Value> {
    pub(crate) original: S,
    pub(crate) applied: S,
    stage: Stage,
}

impl<S> Record<S> {
    /// Whether an apply may have written parts that this still calls untouched.
    pub(crate) fn in_doubt(&self) -> bool {
        matches!(self.stage, Stage::Open | Stage::Unclear)
    }

    pub(crate) fn is_undoing(&self) -> bool {
        self.stage == Stage::Undoing
    }

    pub(crate) fn is_unclear(&self) -> bool {
        self.stage == Stage::Unclear
    }

    pub(crate) fn part<T>(&self, of: impl Fn(&S) -> T) -> Record<T> {
        Record {
            original: of(&self.original),
            applied: of(&self.applied),
            stage: self.stage,
        }
    }

    pub(crate) fn set(&mut self, (original, applied): (S, S)) {
        (self.original, self.applied) = (original, applied);
    }

    pub(crate) fn close(&mut self) {
        if self.stage != Stage::Unclear {
            self.stage = Stage::Closed;
        }
    }

    /// The PC told what became of the apply.
    pub(crate) fn settled(&mut self) {
        self.stage = Stage::Closed;
    }

    pub(crate) fn open(&mut self) {
        if self.stage != Stage::Unclear {
            self.stage = Stage::Open;
        }
    }

    /// The state that nix-win last left.
    pub fn applied(&self) -> &S {
        &self.applied
    }

    /// Marks it for an undo that is about to begin. Save it before the undo: an undo of several
    /// writes that ends between two of them goes on where it was. Only a kind with an
    /// `after_lost_undo` of its own makes use of it.
    pub fn begin_undo(&mut self) {
        if self.stage == Stage::Closed {
            self.stage = Stage::Undoing;
        }
    }
}

impl<S: Clone> Record<S> {
    /// Without the mark of an apply that is about to begin.
    pub(crate) fn before_the_apply(&self) -> Self {
        let mut record = self.clone();
        record.close();
        record
    }
}

impl<S: PartialEq> Record<S> {
    /// Whether nix-win has this, or may have it.
    pub(crate) fn is_ours(&self) -> bool {
        self.original != self.applied || self.in_doubt()
    }
}

impl<S: Clone + PartialEq> Record<S> {
    pub(crate) fn begin(live: S) -> Self {
        Self {
            original: live.clone(),
            applied: live,
            stage: Stage::Closed,
        }
    }

    /// The states after something that found `before` and left `after`. `same` tells whether two
    /// states are the same to the eye of `undo`.
    pub(crate) fn merged_by(&self, before: &S, after: &S, same: impl Fn(&S, &S) -> bool) -> (S, S) {
        let (first, last) = (&self.original, &self.applied);
        let ours = !same(first, last);
        let as_first = same(before, first);
        let unclear = self.is_unclear() && !ours && !as_first;
        let written = before != after;
        if unclear || (!written && (ours || (as_first && first != last))) {
            (first.clone(), last.clone())
        } else if written && (ours || as_first) {
            (first.clone(), after.clone())
        } else {
            (before.clone(), after.clone())
        }
    }

    pub(crate) fn merged(&self, before: &S, after: &S) -> (S, S) {
        self.merged_by(before, after, S::eq)
    }

    /// The record for the next apply, from that of the last generation. `merge` is given it with
    /// and without a doubt about how the last apply ended.
    pub(crate) fn refreshed(&self, merge: impl Fn(&Self) -> (S, S)) -> Self {
        let at = |stage| Self {
            stage,
            ..self.clone()
        };
        let trusting = merge(&at(Stage::Closed));
        let doubting = merge(&at(Stage::Unclear));
        let ((original, applied), stage) = if self.in_doubt() && doubting != trusting {
            (doubting, Stage::Unclear)
        } else {
            (trusting, Stage::Closed)
        };
        Self {
            original,
            applied,
            stage,
        }
    }
}

/// Something that is there or not, below keys or folders that may be missing too.
pub trait Placed: Clone + PartialEq {
    type Place;

    fn same(&self, other: &Self) -> bool;

    fn missing(&mut self) -> &mut Vec<Self::Place>;
}

impl<S: Placed> Record<S> {
    pub(crate) fn merged_placed(&self, before: &S, after: &S) -> (S, S) {
        let (mut first, mut last) = self.merged_by(before, after, S::same);
        let unwritten = first == last;
        // Another setting may have made a key or folder since the record began, or its undo may
        // have taken one away.
        for seen in [&self.original, before] {
            let mut seen = seen.clone();
            if seen.same(&first) && seen.missing().len() > first.missing().len() {
                std::mem::swap(first.missing(), seen.missing());
            }
        }
        if unwritten {
            last = first.clone();
        }
        (first, last)
    }
}

impl Record {
    pub(crate) fn typed<S: DeserializeOwned>(&self) -> Result<Record<S>> {
        let state = |value: &Value| {
            serde_json::from_value(value.clone()).context("the recorded state isn't of this kind")
        };
        Ok(Record {
            original: state(&self.original)?,
            applied: state(&self.applied)?,
            stage: self.stage,
        })
    }
}

impl<S: Serialize> Record<S> {
    pub(crate) fn to_json(&self) -> Result<Record> {
        Ok(Record {
            original: serde_json::to_value(&self.original)?,
            applied: serde_json::to_value(&self.applied)?,
            stage: self.stage,
        })
    }
}

#[cfg(test)]
mod tests;
