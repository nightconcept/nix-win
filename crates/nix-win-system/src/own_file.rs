use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::Pc;
use crate::files::{check_missing_folders, check_no_link, missing_folders};
use crate::record::{Placed, Record};
use crate::setting::{Comparison, Kind, Outcome, Undo, file_place};
use crate::shortcut::{Contents, saved_form};

/// A whole file outside the profile, where no administrator is needed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnFile {
    pub path: PathBuf,
    pub contents: Contents,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FileState {
    #[serde(with = "crate::found")]
    pub contents: Option<Contents>,
    /// The folders above it that aren't there, the topmost first. Undoing deletes them again once
    /// they are empty.
    pub missing_folders: Vec<PathBuf>,
    /// The file is a symbolic link to where it really is.
    #[serde(default)]
    pub is_symbolic_link: bool,
}

impl Placed for FileState {
    type Place = PathBuf;

    fn same(&self, other: &Self) -> bool {
        self.contents == other.contents
    }

    fn missing(&mut self) -> &mut Vec<PathBuf> {
        &mut self.missing_folders
    }
}

impl OwnFile {
    fn file(&self) -> PathBuf {
        saved_form(&self.path.display().to_string()).into()
    }
}

impl Kind for OwnFile {
    type State = FileState;

    fn target(&self) -> String {
        format!("the file {}", self.path.display())
    }

    fn key(&self) -> String {
        file_place(&self.path)
    }

    fn validate(&self) -> Result<()> {
        if !self.path.is_absolute() || Path::new(&self.file()).parent().is_none() {
            bail!("not the full path of a file: {:?}", self.path);
        }
        Ok(())
    }

    fn needs_admin(&self) -> bool {
        false
    }

    fn read(&self, pc: &Pc) -> Result<FileState> {
        let path = self.file();
        Ok(FileState {
            contents: pc.files.read(&path)?.map(Contents),
            missing_folders: missing_folders(&*pc.files, &path)?,
            is_symbolic_link: pc.files.is_symbolic_link(&path)?,
        })
    }

    fn merge(
        &self,
        record: &Record<FileState>,
        before: &FileState,
        after: &FileState,
    ) -> (FileState, FileState) {
        record.merged_placed(before, after)
    }

    fn check_write(&self, pc: &Pc) -> Result<()> {
        check_no_link(&*pc.files, &self.file())
    }

    fn check_state(&self, recorded: &FileState) -> Result<()> {
        check_missing_folders(&recorded.missing_folders, &self.path)
    }

    fn compare(&self, live: &FileState) -> Comparison {
        let path = self.path.display();
        match &live.contents {
            Some(contents) if *contents == self.contents => Comparison::Same,
            Some(_) => Comparison::Differs(format!("replace the file {path}")),
            None => Comparison::Differs(format!("make the file {path}")),
        }
    }

    fn write(&self, pc: &Pc, _: &FileState) -> Result<Outcome> {
        pc.files.write(&self.file(), &self.contents.0)?;
        Ok(Outcome::changed())
    }

    fn has_more_than_folders(&self, record: &Record<FileState>) -> bool {
        record.part(|state| state.contents.clone()).is_ours()
    }

    fn is_edited(&self, live: &FileState, record: &Record<FileState>) -> bool {
        live.contents != record.applied.contents
            || self.plan_undo(live, record) == Undo::ChangedByHand
    }

    // Else the original would look as if someone else had put it back.
    fn after_lost_undo(&self, live: &FileState, record: &Record<FileState>) -> FileState {
        match live.contents == record.original.contents {
            true => live.clone(),
            false => record.applied.clone(),
        }
    }

    fn plan_undo(&self, live: &FileState, record: &Record<FileState>) -> Undo {
        let ours = record.original != record.applied;
        let undo = match Undo::of(&live.contents, &record.part(|state| state.contents.clone())) {
            // There are still the empty folders that nix-win made.
            Undo::Nothing if ours && *live != record.original && live.contents.is_none() => {
                Undo::PutBack
            }
            undo => undo,
        };
        match undo {
            // Someone moved the file away since, and left the link. It may lead nowhere for now.
            Undo::PutBack if live.is_symbolic_link => Undo::ChangedByHand,
            undo => undo,
        }
    }

    fn put_back(&self, pc: &Pc, _: &FileState, record: &Record<FileState>) -> Result<Outcome> {
        match &record.original.contents {
            Some(Contents(bytes)) => pc.files.write(&self.file(), bytes)?,
            None => pc.files.remove(&self.file())?,
        }
        for folder in record.original.missing_folders.iter().rev() {
            pc.files.remove_folder_if_empty(folder)?;
        }
        Ok(Outcome::changed())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::LiveFiles;
    use crate::testing::FakePc;

    #[test]
    fn a_file_is_replaced_and_put_back_to_the_byte() {
        let temp = tempfile::tempdir().unwrap();
        let live = Pc {
            files: Box::new(LiveFiles),
            ..FakePc::default().pc()
        };
        let file = OwnFile {
            path: temp.path().join("new/sub/f"),
            contents: Contents(b"new".to_vec()),
        };
        for pc in [FakePc::default().pc(), live] {
            let mut record = file.record(&pc, None).unwrap();
            let live = file.read(&pc).unwrap();
            assert!(matches!(file.compare(&live), Comparison::Differs(t) if t.starts_with("make")));
            assert!(file.apply(&pc, &mut record).unwrap().changed);
            assert_eq!(file.compare(&file.read(&pc).unwrap()), Comparison::Same);
            file.undo(&pc, &mut record).unwrap();
            assert!(!temp.path().join("new").exists());

            pc.files.write(&file.file(), &[0, 159]).unwrap();
            let mut record = file.record(&pc, None).unwrap();
            file.apply(&pc, &mut record).unwrap();
            file.undo(&pc, &mut record).unwrap();
            assert_eq!(pc.files.read(&file.file()).unwrap(), Some(vec![0, 159]));
            file.apply(&pc, &mut record).unwrap();
            pc.files.write(&file.file(), b"edited").unwrap();
            let undone = file.undo(&pc, &mut record).unwrap();
            assert!(undone.changed_by_hand.is_some() && !undone.changed);
            pc.files.remove(&file.file()).unwrap();
        }
    }
}
