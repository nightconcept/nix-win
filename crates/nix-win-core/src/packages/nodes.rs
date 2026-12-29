//! The Nodes that Scoop has. Each comes with an npm of its own, and keeps the global packages in its own
//! `persist` folder: they go with it, and another Node starts without them.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use nix_win_packages::npm::{self, BUNDLED_WITH_NODE, Npm};
use nix_win_packages::{Action, Change, scoop};

use super::{Packages, trial};

/// Whether a Scoop app brings npm: `nodejs`, `nodejs-lts`, or one such as `nodejs22` from the `versions`
/// bucket.
pub(super) fn is_node(app: &str) -> bool {
    let app = app.to_ascii_lowercase();
    app.strip_prefix("nodejs")
        .is_some_and(|rest| rest == "-lts" || rest.bytes().all(|b| b.is_ascii_digit()))
}

/// What a Scoop plan does to the Nodes.
#[derive(Debug, Default)]
pub(super) struct Nodes {
    /// Those that Scoop is to install, in that order. It puts the last one first in the Path of new
    /// terminals.
    pub coming: Vec<String>,
    pub going: Vec<Leaving>,
}

#[derive(Debug)]
pub(super) struct Leaving {
    pub name: String,
    /// Scoop deletes its `persist` folder too.
    pub with_data: bool,
    /// The global packages in its folders.
    pub packages: BTreeSet<String>,
}

impl Nodes {
    pub fn leaving(&self, node: &str) -> Option<&Leaving> {
        let mut going = self.going.iter();
        going.find(|leaving| leaving.name.eq_ignore_ascii_case(node))
    }

    pub fn comes(&self, node: &str) -> bool {
        let mut coming = self.coming.iter();
        coming.any(|coming| coming.eq_ignore_ascii_case(node))
    }

    /// One line for each package that goes with its Node. `removed` are those that npm uninstalls before.
    pub fn lines(&self, removed: &BTreeSet<&str>, again: &[npm::Package]) -> Vec<String> {
        let mut lines = Vec::new();
        for leaving in &self.going {
            let packages = leaving.packages.iter();
            for name in packages.filter(|name| !removed.contains(name.as_str())) {
                let node = &leaving.name;
                let mut line = match leaving.with_data {
                    true => format!("npm: {name} is deleted with {node}"),
                    false => format!("npm: {name} goes out of use with {node}; its files stay"),
                };
                if again.iter().any(|package| package.name == *name) {
                    line += &match self.coming.last() {
                        Some(coming) => format!(", and it is installed again for {coming}"),
                        None => ", and it is installed again".into(),
                    };
                }
                lines.push(line);
            }
        }
        lines
    }
}

fn packages_in(folder: &Path) -> Result<BTreeSet<String>> {
    let list = |folder: &Path| -> std::io::Result<Vec<String>> {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.file_type()?.is_file() && !name.starts_with('.') {
                names.push(name);
            }
        }
        Ok(names)
    };
    let folder = folder.join("node_modules");
    let read = || -> std::io::Result<BTreeSet<String>> {
        let mut packages = BTreeSet::new();
        for name in list(&folder)? {
            if name.starts_with('@') {
                let scoped = list(&folder.join(&name))?.into_iter();
                packages.extend(scoped.map(|package| format!("{name}/{package}")));
            } else if !BUNDLED_WITH_NODE.contains(&name.as_str()) {
                packages.insert(name);
            }
        }
        Ok(packages)
    };
    match read() {
        Err(e) if e.kind() == ErrorKind::NotFound && !folder.exists() => Ok(BTreeSet::new()),
        found => found.with_context(|| format!("couldn't list {}", folder.display())),
    }
}

fn follow(path: &Path) -> PathBuf {
    trial::resolved(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Without the prefix of a path with its links followed.
fn written(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\").map_or(text.clone(), Into::into)
}

impl Packages<'_> {
    /// Look at the Nodes in a Scoop plan. One whose packages can't be listed isn't removed.
    pub(super) fn nodes_of(&self, plan: &mut scoop::Plan) -> Nodes {
        let of_nodes = plan.changes.iter().filter(|change| is_node(&change.name));
        let of_nodes: Vec<Change> = of_nodes.cloned().collect();
        let mut nodes = Nodes::default();
        for change in &of_nodes {
            let name = change.name.clone();
            match change.action {
                Action::Install { .. } => nodes.coming.push(name),
                Action::Uninstall => match self.packages_that_go_with(&name) {
                    Ok(packages) => {
                        let is_purge = |c: &Change| c.action == Action::Purge && c.name == name;
                        nodes.going.push(Leaving {
                            with_data: of_nodes.iter().any(is_purge),
                            name,
                            packages,
                        });
                    }
                    Err(error) => {
                        let why = format!("{error:#}; `scoop uninstall {name}` removes it");
                        plan.keep(&name, &why);
                    }
                },
                _ => {}
            }
        }
        nodes
    }

    fn packages_that_go_with(&self, node: &str) -> Result<BTreeSet<String>> {
        let packages = self.packages_of_node(node);
        packages.context("it stays, because the npm packages that would go with it can't be listed")
    }

    /// The global packages in the folders of a Node. With a global folder elsewhere, as the user's own npm
    /// settings can have it, only those that are left in the folder that Scoop gave it.
    fn packages_of_node(&self, node: &str) -> Result<BTreeSet<String>> {
        let root = self.setup()?.root;
        let data = root.join("persist").join(node);
        let mut packages = packages_in(&data.join("bin"))?;
        let program = self.npm_of_node(node)?;
        if program.is_file() {
            let folder = self.npm_at(program).global_folder()?;
            let own = [data, root.join("apps").join(node)];
            if own.iter().any(|own| trial::is_in(&folder, own)) {
                packages.extend(packages_in(&folder)?);
            }
        }
        Ok(packages)
    }

    pub(super) fn npm_of_node(&self, node: &str) -> Result<PathBuf> {
        let apps = self.setup()?.root.join("apps");
        Ok(apps.join(node).join("current").join("npm.cmd"))
    }

    /// Whether Scoop finished the install of a Node: it writes a record last.
    pub(super) fn is_installed(&self, node: &str) -> bool {
        let mut records = ["scoop-install.json", "install.json"].iter();
        let npm = self.npm_of_node(node);
        npm.is_ok_and(|npm| records.any(|file| npm.with_file_name(file).is_file()))
    }

    /// The global folder of an npm, written so that it is known again: with every link followed, and by way
    /// of `current` in the version of a Node that this leads to, since that changes with an update.
    pub(super) fn known_folder(&self, npm: &Npm) -> Result<String> {
        Ok(self.known_again(&npm.global_folder()?))
    }

    pub(super) fn known_again(&self, folder: &Path) -> String {
        let mut folder = follow(folder);
        let apps = self.setup().map(|setup| follow(&setup.root.join("apps")));
        if let Ok(apps) = apps
            && let Ok(inside) = folder.strip_prefix(&apps)
            && let Some(app) = inside.iter().next()
        {
            let current = apps.join(app).join("current");
            if let Ok(inside) = folder.strip_prefix(follow(&current)) {
                folder = inside.iter().fold(current, |path, part| path.join(part));
            }
        }
        written(&folder)
    }

    /// Scoop's root folder, written so that it is known again.
    pub(super) fn known_root(&self) -> Option<String> {
        let setup = self.setup().ok()?;
        Some(written(&follow(&setup.root)))
    }

    /// The folder with the `node.exe` that an npm belongs to. An npm that updated itself is in a folder of
    /// its own: `bin` in the Node's, which Scoop keeps in `persist`.
    pub(super) fn folder_of_node(&self, npm: &Path) -> Option<PathBuf> {
        let has_node = |npm: &Path| {
            let folder = npm.parent()?;
            let is_there = folder.join("node.exe").is_file();
            is_there.then(|| folder.to_path_buf())
        };
        has_node(npm).or_else(|| has_node(&self.npm_of_node(&self.node_of(npm)?).ok()?))
    }

    /// The Node of Scoop's that a file is of.
    pub(super) fn node_of(&self, file: &Path) -> Option<String> {
        let lower = |path: &Path| PathBuf::from(path.to_string_lossy().to_lowercase());
        let (root, file) = (lower(&self.setup().ok()?.root), lower(file));
        let inside = ["apps", "persist"].map(|part| file.strip_prefix(root.join(part)).ok());
        let node = inside.into_iter().flatten().next()?.iter().next()?;
        Some(node.to_string_lossy().into_owned()).filter(|node| is_node(node))
    }

    /// Asked right before Scoop removes a Node. It stays when one that is to stay isn't as planned, and when
    /// it has a package that wasn't listed. `failed` are the apps that aren't as planned.
    pub(super) fn refuse_node(
        &self,
        nodes: &Nodes,
        node: &str,
        failed: &BTreeSet<String>,
    ) -> Result<()> {
        let Some(leaving) = nodes.leaving(node) else {
            return Ok(());
        };
        let mut others = failed.iter().filter(|app| is_node(app));
        if let Some(other) = others.find(|other| nodes.leaving(other).is_none()) {
            bail!(
                "it stays with its npm packages, because {other} couldn't be installed or updated"
            );
        }
        let now = self.packages_that_go_with(node)?;
        if let Some(name) = now.difference(&leaving.packages).next() {
            bail!("it stays, because its npm package {name} came after the changes were listed");
        }
        Ok(())
    }
}
