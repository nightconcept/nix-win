# Architecture

```text
flake.nix + flake.lock ─► nova-nix eval ─► entries ─► plan ─┬─► pc.json    nova-nix applies it
                          (our modules)   (Applier::prepare) └─► the rest   win-rebuild applies it
```

`win-rebuild` holds no Nix parser. Everything it writes is in `%LOCALAPPDATA%\nix-win`:
`trees` (inputs, by `narHash`), `nova-nix`, `plans`, `store` (only if someone's Nix code fetches), `packages` (the
package managers' scratch), `lock` (held by a run that reads or changes apps), `tmp`, `taskbar` (the
layout of the pins), `scripts` (cleared at the next run) and `state`. Only `state` can't be made again.

**A trial** has `NIX_WIN_CACHE` set to another folder. Every administrator step then counts as declined, Explorer is left alone
and no winget app is changed. npm changes something only if its program and its global folder, by `npm prefix -g`, are in
that folder once every link is followed, and it is held to that global folder. Scoop does only if that is so for its root, its
config, its folder for all users (`SCOOP_GLOBAL`, else below ProgramData) and its downloads. What isn't held back, and what
such a run says: Scoop still writes your own Path and variables and makes Start menu entries. What an app's own install
script does isn't held back either, nor are the settings of the config: files, registry values and the rest go where it says.

## Parts

| Where | Does |
|---|---|
| `core/src/lock.rs`, `flake.rs` | Read `flake.lock`, refuse a stale one, evaluate a host |
| `core/src/fetch/`, `nar.rs` | Fetch an input when the evaluation first needs it, and check its hash |
| `core/src/nova.rs` | The pinned nova-nix: download, evaluate, `pc switch`; `nova/edits.rs` tells changed settings from files |
| `core/src/plan.rs`, `render.rs` | The plan on disk, and TOML and JSON files |
| `core/src/kinds/` | The `Applier` trait and the appliers |
| `core/src/wanted.rs` | What a plan asks, as the settings of `crates/nix-win-system` |
| `core/src/switch.rs` | The steps of a switch and of `restore`, over traits for nova-nix, the administrator and the apps |
| `core/src/state.rs` | What is remembered, and the lock |
| `core/src/status.rs` | `status` and `restore` |
| `crates/nix-win-system` | Each kind of setting: read, compare, apply, undo, and the administrator's process |
| `core/src/packages/` | Scoop, winget and npm apps of a plan: compare, apply, `update-versions` |
| `crates/nix-win-packages` | How each package manager is read and driven; knows no plan and no Nix |
| `core/src/commands.rs`, `crates/win-rebuild` | The commands |
| `lib/`, `modules/system`, `modules/home` | `windowsSystem`, the options, and their entries |
| `data/scoop-names.nix` | Which Scoop app stands for which nixpkgs package |

(`core` is `crates/nix-win-core`.)

- **Lazy inputs.** `call-flake.nix` ends the evaluation with `nix-win:fetch:<node>:` when it needs an
  input that isn't here. `flake.rs` fetches it and starts again.
- **Home Manager** is its own shared NixOS/nix-darwin module with a changed `lib`, in `lib/overlay.nix`:
  `types.path` and submodules take `C:/...`.
- **No builds.** A file has to come from `writeTextFile` as nixpkgs has it, from data (`pkgs.formats.toml` and
  `json`, and `yaml` without tags) or from a path outside the store. `modules/home/files.nix` decides, and names any
  other file as an error. Of nixpkgs' other formats, `ini`, `keyValue`, `gitIni`, `php`, `plist` and `systemd` are
  text; `lua`, `xml`, `hocon`, `hcl1`, `javaProperties`, `pythonVars`, `configobj`, `libconfig`, `nixConf`, `cdn` and
  `elixirConf` need a build. YAML is written with every text quoted, which reads the same in YAML 1.1 and 1.2.
- **Bash is never evaluated.** An `onChange` of Home Manager is found by its definition, not its text: the text often
  names a program, and nova-nix takes up to a minute for that or fails.
- **Where files go.** `modules/home/file-locations.nix` has the programs that read another folder on Windows, and
  `windows.fileLocations` adds to it or changes it: `".config/x" = "AppData/Roaming/x"`, or null for a file that is right
  where it is. A file below an XDG folder with no location gets a note. `XDG_CONFIG_HOME` in `home.sessionVariables` has to
  be the folder of `xdg.configHome`, or programs would look where no file is. VS Code, VSCodium, Cursor and Windsurf use
  Scoop's portable folder, unless their `package` is null and `scoop.apps` doesn't have them.
- **The PowerShell profile** is a file entry made in `modules/home/powershell.nix`, below `xdg.userDirs.documents`. All
  code in it is quoted, and `shellInit`, `interactiveShellInit` and each hook run apart, so a mistake fails alone. The
  hooks of starship, mise and zoxide (`powershell-hooks.nix`) have `enablePowerShellIntegration`, as Home Manager has for its shells. Aliases, `interactiveShellInit` and the hooks are
  skipped by `pwsh -Command` and scripts. The profile first keeps every alias and function that PowerShell has
  (`$nixWinOwn`). An alias with the name of what it runs, such as `ls = "ls -Force"`, calls the kept command when that has
  each option by its full name. With any other option, as in `cp -i` or `ls --color=auto`, it calls the program of that
  name on Path, and without one it gives an error and runs nothing. Only `mkdir -p` works without a program.
  An alias with arguments steps through its pipeline, so input reaches the command as it arrives, as text or objects. A
  value with several statements (`;`, `&&`) or a redirection (`> log`, `2>&1`) collects its piped input first, since
  PowerShell can't step through those. Inside quotes, `{ }` and `( )` they don't count.
  Such a value also hides a program's failure from `&&` and `$?`, but not from `$LASTEXITCODE`: with
  `build = "cargo build 2>&1"`, `build && deploy` goes on after a failed build.
  The module finds a redirection by its own reading of the text, which misses rare forms. A `>` after a quote inside
  `"$( )"`, after quotes of mixed kinds such as `“a"`, or after a `<# #>` with a quote in it, leaves its file empty. A
  `>` that redirects nothing, such as in `first>marker` or in curly quotes, and one two brackets deep make the alias
  wait for all its input. A body in `programs.powershell.functions` runs as it is written.
- **Stale locks.** `flake.rs` compares flake.lock with flake.nix before the evaluation. A `follows` that an
  input's own flake may declare is checked after it, when that input is here.
- **Output.** Everything is printed by `print_out` and `print_err` in `win-rebuild`'s `main.rs`, which take logins
  out of URLs. A command gives its text to `say` or returns it.
- **Slow to evaluate:** the `outPath` of a package. Compare and name packages with `lib.getName`.

## A switch, and what is saved when

What nix-win remembers about a PC is in one folder, `%LOCALAPPDATA%\nix-win\state`: `state.json`, `plans/` with the plan
and files of each generation, `replaced/` with a copy of what someone else changed and nix-win replaced and of pins that
it couldn't put back, and `lock` and `turn`. `state.json` is one file, so that no two parts of it can disagree. It is written beside itself, put on the disk and moved into place.

| In `state.json` | Is |
|---|---|
| `generations` | Number, time, plan, and how it ended: `unfinished`, `partial` with the reasons, or `finished` |
| `current` | The generation this PC was last brought to, or was on the way to. None after a `restore` |
| `settings` | What win-rebuild set and hasn't put back, each with its `Record`, in the order it was first set. A record says whether an apply or an undo of it was begun and not closed |
| `runs` | Each time a generation was applied, with the record of its apps |
| `novaNix`, `explorer` | nova-nix may hold settings of ours; Explorer has to restart |

The records belong to the PC and not to a generation. One setting has one record, with what was there before nix-win
first set it, however many generations and rollbacks came since.

The steps, with every save (**S**). A save that fails ends the switch at once, so nothing changes that couldn't be written down.

1. Take `lock` and keep it to the end, and put a new name in `turn`. Wait until no administrator's step of an earlier run is
   at work. Only then read the state.
2. Compare everything with the PC. Stop, with nothing changed, when nova-nix refuses its part, a change isn't allowed or
   not possible here, two settings write one place, a file or value that nix-win has to know can't be read, or a file or
   shortcut is no longer as nix-win left it (unless `--force`, which first puts a copy of it in `replaced/`). List what
   changes, and apart from that each setting that was changed since nix-win set it, with what it is and becomes.
3. Open the generation as unfinished. **S**
4. Apps, which step 2 compared and listed by name: save what is expected (**S**), apply, save what was done (**S**). A problem
   with an app is kept for the end. The `lock` of the cache is held from the look at the apps to the end of this step.
   Before an app changes, folders go back to what opened them before nix-win if the config no longer has
   `shell.fileManager`, or has another one that is there already. After the apps they go back if their program is gone.
   Both keep the record. **S** before and after each.
5. Undo the user's settings that were dropped or whose place another setting takes, the last one first, except the
   taskbar. **S** before each, with its record as begun, and after it.
6. The user's part, by `nova-nix pc switch`, which is all or nothing. Before it, note that nova-nix may hold something (**S**),
   and set what someone else changed of its settings to what nova-nix wrote there last. If it fails, the switch ends here
   as partial.
7. Apply the user's other settings, the taskbar last. **S** before each, with a record made just then and marked as
   begun, and after it.
   An apply first puts back the parts that the setting no longer asks for. A file that step 5 left to someone else isn't
   written, also by another setting or nova-nix, and the switch ends as partial.
8. The administrator's step, with at most one prompt: undo what was dropped, the last one first, apply the rest, then run
   `system.activationScripts`. The policies of the taskbar stay out of it while their layout isn't written or a pin in it
   is missing. **S** before it, with all of these as begun, in records made just then, and with every record
   it gives back. If it did nothing (declined or refused), the records are those from before.
9. Undo a dropped taskbar, once its policies are gone. That restarts Explorer if the pins go back. **S** before and after.
10. Restart Explorer if a change needs it, step 9 didn't do it already, and no folder window is open. Else the switch says why,
    and it stays due: `status` and `check` name it, and the next switch does it. **S** before and after.
11. Run `windows.activation`. **S** before and after each.
12. The generation is finished, or partial with the reasons. **S**

- **After a kill or a failure** the next `switch`, `--rollback` or `restore` starts from `settings`, whatever step the last
  one reached: a setting that isn't wanted is undone, the others are applied. Only a record that was begun and not closed is in doubt. It is settled first,
  part by part: a part that is as the setting wants it is the work of the run that was killed, any other isn't. A record
  that is closed is in no doubt, so a value that equals the config after a failure that wrote nothing is the user's.
- **The parts of a setting** (`Kind::parts`), such as the values of a startup entry or the start type of a service, are
  judged and put back one by one. One that someone else changed stays and is named, and the rest goes back. Each part
  has a place, such as a registry value, and that place is what counts when a value moves to another kind or to
  nova-nix: whoever has it loses it by an undo, also when someone else changed it, and only then does the next one record
  the original. If that undo fails,
  the next one isn't applied. Where the administrator's step would have to do both, the switch is refused and
  says to take the value out of the config first, or for an older generation out of the current one: its records are made
  before the prompt, so they can't have what an undo in the step puts back.
- **A part that the config no longer asks for,** such as the command of a startup entry that is still turned on, or the
  program of a task, goes back in that same switch, inside the apply of its setting. One that someone else changed stays
  and is named. From then on it is no longer nix-win's in the record, so what is there is the original of a config that
  asks for it again. It needs no record of its own: the original in the record is still the first one, and putting it back
  twice does no harm after a kill. An older `state.json` can have parts that no setting asks for; the next apply puts
  them back.
- **An administrator's step can outlive its win-rebuild:** Ctrl+C and Task Manager don't reach it. It holds a lock of its
  own, `nix-win-elevated\<SID>.lock` below Program Files, from its start to its end. Before each operation it checks that
  `lock` is held and that `turn` still has the name from its command line, and otherwise stops. So a prompt that is
  accepted too late does nothing, and one that was accepted ends after the change, DISM call or script that it is at.
  A new run says that it waits for that, and goes on by itself; there is no time limit, since a write that is still
  to come can't be taken back. Windows gives both locks back when a process ends, so a crash leaves none, and nothing
  goes by process numbers, which Windows uses again. `status`, `check` and `dry-activate` don't wait: they say that
  what they show may change. The locks are for one user; two users of a PC don't wait for each other.
- **What win-rebuild and the administrator's step start** (nova-nix, scripts, Windows' own tools) Windows ends together
  with them, so a kill leaves no writer behind. nova-nix takes back what a stopped run did at its next start. A program
  that an activation script started goes on: nix-win doesn't know what it is for.
- **An edit by someone else** is told from the records and the PC alone, however the last run ended, and for each part
  by itself: nix-win has the part, and it is not what nix-win last wrote, not the original and not what is wanted now, and
  the last config didn't ask for just that. What becomes of it depends on what it is:
  - **A setting** (all but files and shortcuts) that the config still asks for is set again, also when it was changed after
    step 2. It is listed under a title of its own, and a copy of what was there goes to `replaced/`. The original in the
    record stays the first one, so `restore` still goes back to before nix-win.
  - **A file or a shortcut** stops the switch before it changes anything. That goes for all that has a record and is no
    longer as nix-win last left or found it: also one that nix-win never wrote, since it was as wanted already, one that
    someone deleted, and one that someone set back to what it was before nix-win. Only the edit that the config asks for
    now is let through. `--force` replaces what step 2 found, and no
    more: one that was edited later stays, and the switch ends as partial. What `--force` was given for also holds for
    the next switch when that one was stopped; the copy is in `replaced/`.
    `check` and `dry-activate` name such a file apart from what is set again and say that a switch wouldn't start; `check`
    then fails.
  - **What the config drops** stays, whatever it is, and is named. The exception is a file
    of nova-nix (one below the profile): it stops the switch too, since nova-nix does all of its part or nothing. The refusal names the file and says
    how to keep it: copy it to another place, switch with `--force`, and put it back. That `--force` deletes the file or
    puts back what was there before. nova-nix first sets the edited one aside and says where, and from then on it holds
    nothing at that path, so what is put back there stays.
  - **An edit that the config then asks for** is nix-win's from that switch on. The original stays the first one, so an undo
    puts back what was there before nix-win, and not the edit. When the config asks for the same as before, what someone
    added to it that no setting names, such as a hotkey of a shortcut, stays theirs: an undo leaves that shortcut and names it.
    This doesn't hold when the config also changes from a shortcut to a file, or back: the first original is then forgotten.
    What someone sets to just what the config asks for while the prompt is open counts as nix-win's.
- **Edits of what nova-nix set.** nova-nix refuses all of its part for one edit, with exit code 0 in a dry run, and its
  `--force` would replace files too. So win-rebuild reads the refused items from the dry run and what they were last
  from nova-nix's record, `%LOCALAPPDATA%\nova-nix\pc\state.json`. It writes that back (`core/src/nova/edits.rs`), and
  nova-nix, called without `--force`, finds its own again, knows the first original, and still refuses a file, also one
  edited at that very moment. An entry that is gone from the user's Path is added again. A value that the config drops
  gets what nova-nix wrote only while nova-nix works, and then what someone else had set.
- **What nix-win never wrote is nobody's edit,** except a file or a shortcut: a service, task, feature, value or Store app that
  wasn't here and comes, or one that was as wanted already and that an app or Windows sets to something else. What is there then is the original, so the
  setting replaces it and lists the change, and an undo brings it back. Only what comes or changes while the prompt is open
  stays for that once, and the switch ends as partial: the records of the step are saved by then, and a kill would lose it.
  The next switch goes on.
- **What counts as an edit in some kinds.** For a service only the start type
  counts, since services start and stop by themselves; whether it runs is no reason to keep or to lose the start type.
  Turning a task or a startup entry that nix-win made on or off counts too, but an undo still takes it away. Windows writes
  that into the task's XML, so it is left out where two are compared.
  A task that someone made again under the name of one of nix-win's has no longer `nix-win` as its `<Source>`. Two things
  tell it from a task that was never nix-win's: that mark in the task, and the record, which has the task that nix-win
  made there and what was there before. With such a record the task is set again like any setting, and its whole XML goes
  to `replaced/`, to be imported from there. Without one, the switch is refused before the prompt, also with `--force`.
  A Store app
  that is back after nix-win removed it counts. The
  taskbar's layout is nix-win's own file: it is written again, and a copy of the edited one is kept.
- **A file with something of its own.** A file or shortcut that is a symbolic link is refused before anything changes, also
  with `--force`, and an undo leaves it, also one that leads nowhere for now. A file that is replaced keeps its access rights, attributes and streams, and so
  has them after a `restore`.
- **Undo comes before nova-nix**, so that a value that moves from win-rebuild to nova-nix is first put back, and nova-nix
  records the first original. If the undo fails, the switch ends there as partial. In the other direction nova-nix puts
  it back in step 6, before step 7 applies it.
- **The taskbar waits** for the administrator's step: Windows would read the layout again while its policies are set.
- **One restart of Explorer for each run.** When the undo of the pins fails, Explorer may have restarted already, so step 10
  leaves its own restart to the next switch.
- **Pins need what they point at,** since Explorer leaves out what isn't there when it reads a layout. So a pin of an `.exe`
  or a `.lnk` fails when the file is missing, a `.lnk` also when the file or folder that it starts is, and one by app ID when
  `shell:AppsFolder` doesn't have it 15 looks later: Windows lists a new shortcut or Store app a little late. A link that
  names no file, such as one to a Store app, passes. This is asked before the layout is written, before its policies are
  set, and before each restart of Explorer that would make it read the layout, whatever that restart is for. The switch
  then ends as partial and names the pin: install its app, or take it out of `taskbar.pins`.
- **The pins go back** while Explorer is down, in an order in which an Explorer that starts after a kill loses none, since it
  drops a pin whose link is missing: the original links, the list in `Taskband`, the mark there by which Explorer notes the
  layout that it read, and last nix-win's own links go. They are back once the list and the bytes of the original links are
  right. The mark also tells after a kill that they were back, so pins that someone changes after that are theirs.
- **Pins that someone changed stay,** and so do those of an Explorer that read the layout while no win-rebuild ran. Whenever the
  record of the taskbar is about to go (`Work::forget`, for a `restore`, a dropped setting and a rollback alike), the PC is compared
  with it byte for byte: the list, and each link of `TaskBar` and `ImplicitAppShortcuts`. If anything isn't as it was, also when
  an app only wrote a link again, the ones from before nix-win are first saved in a folder `replaced/…-the taskbar pins`, which
  the message names. It has the links, a `Taskband.reg`, a script that puts back these and nothing else while Explorer is down,
  and a text with the command for it. Only once that copy is there does the record go, so `status` doesn't bring it up again.
- **Pins** come back by themselves only if Explorer never read nix-win's layout, or read it in a restart by nix-win, which
  saves the pins before and after. So the record says from the save before the layout is written until that restart that
  Explorer may read it.
- **A folder window that opens meanwhile:** the script that asks Explorer to exit counts the folder windows again right
  before that, and puts the restart off if one is open.
- **Folders always open in something.** `shell.fileManager` is several values, and Windows starts what `DelegateExecute` and
  the command of a verb say together. Each write is in an order in which no verb leads to nothing in between: what
  a verb is to call comes before the verb, and goes after it. A program that isn't there touches nothing. When the one in
  use is gone, folders go back to what opened them before nix-win, and to File Explorer if that is gone too; the switch ends
  as partial and names the program. `status`, `check` and `dry-activate` name one that isn't there. The record keeps the
  first original, so it comes back if its program does.
- **Apps come before settings,** since a task checks its program, a taskbar pin its file and a script its command when they are
  applied. A setting that fails for want of an app that failed is applied by the next switch. The activation scripts of the
  user and the lookup of `pwsh` get the Path as the registry has it by then, so they find a new app.
- **App removals** happen in step 4 too: the package managers remove and install in an order of their own. A dropped setting
  that points at a dropped app is undone only after that, except the program that opens folders.
- **What a killed run left beside the apps,** such as a pause in Scoop's config, is cleaned up by the next switch, rollback or
  `restore`, whatever apps its plan has. When that fails, the run ends as partial and each next one tries again.
- **The same plan again** continues the current generation and makes no new one.
- **A rollback** makes no generation. It applies the plan of an older one in the same steps. After one that didn't
  finish, `--rollback` finishes it and goes no further.
- **The command that goes on** with what the user last asked for is `State::command_to_go_on`: `restore`, `switch` or
  `--switch-generation N`. Every message names that one, and a test runs each command that a message names.
- **`restore`** first says that no generation is current (**S**), then does the administrator's undos, the user's undos,
  the last one first, and `nova-nix pc remove`. Then it undoes the taskbar and restarts Explorer, as steps 9 and 10 do.
  Apps stay. A setting that can't be
  read is named and stays in the state for the next `restore`; the others go back.
- **By hand or not:** win-rebuild can tell that a setting is no longer as it left it, but not who changed it. It says only that.

### What it can't do

- **After a kill right after the first write of a file,** someone who puts back what was there before leaves the PC as if
  nix-win had never written it. So the next switch writes it again and doesn't stop. The original is in the record.
- **After a kill in the middle of a write,** a value or a file that someone else then set to just what the config asks counts as
  nix-win's. For a service that is also so for `automatic` and `automatic-delayed`, which Windows writes in two steps.
- **Explorer read the layout while no win-rebuild ran:** at a sign-in before the restart, after a kill during it, or as soon as
  the policies are set, which newer builds of Windows do without a restart. nix-win can't tell those pins from the user's
  then. They stay as they are, and `restore` says so and where the earlier ones are.
- **An app that goes between two runs** while a restart for its pin is put off: the Explorer of the next sign-in reads the
  layout without that pin. Raise the pin's `generation` once the app is back.
- **An app that goes while the administrator's prompt is open:** its pin is missing and the switch names it; a new `generation`
  brings it back.
- **A pin whose app was uninstalled** later stays without a word until the list of pins changes. From then on each switch ends
  as partial, and the pins stay as they were, until it is taken out of the list. A dry run doesn't look for the apps of pins.
- **An open folder window** puts off the restart of Explorer. nix-win closes none that it sees. One that opens in the
  milliseconds between the last count and Explorer's exit closes. Until the restart new pins, and what Explorer reads only
  at its start, don't show.
- **A file manager that is there but doesn't work** isn't noticed. To have folders open in File Explorer again, take
  `shell.fileManager` out of the config, and run this in PowerShell (Win+X opens a terminal):

  ```powershell
  $keys = 'Folder\shell\open\command', 'Folder\shell\explore\command',
    'CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command'
  $keys | ForEach-Object { Remove-Item "HKCU:\Software\Classes\$_" -ErrorAction Ignore }
  ```

- **Without `shell.fileManager`** folders open in what opened them when nix-win first set it, which can be another copy of the
  same program. Arke also registers itself at its start while "Open folders in Arke" is on in its own settings. Turn that
  off too before you drop `shell.fileManager` or run `restore`.
- **One file manager for another whose app comes in the same switch:** if the old app goes first, folders open in nothing from
  then until the end of step 4.
- **A kill during the cleanup of the apps,** when an app and `shell.fileManager` were dropped together and the same program opened
  folders before nix-win too: folders open in nothing until the next switch mends it.
- **Windows' services go on after a kill.** Ending `dism.exe` or PowerShell doesn't end what a service of Windows does for it,
  such as with a feature or a Store app. Windows may finish that after the next run has read the PC. The next run then
  shows it. The same goes for a program that a package manager started, such as winget's installer or npm's Node.
- **A kill during step 4** leaves apps whose fate wasn't seen. A switch brings them to what the config asks. A rollback leaves
  and names each that is there and undeclared, and doesn't say so of one that was removed.
- **An app that nix-win installed and someone uninstalled and installed again** by hand counts as nix-win's in a rollback. One
  that someone had, a cleanup removed and a later config brought back counts as theirs and stays, without a word.
- **A look waits for a switch:** `status`, `check` and `dry-activate` stand still while another run is at the apps.
- **A second Node beside the first:** a terminal that was open before keeps the first one and its npm, so a run in it compares
  with those. An npm package that nix-win installed and that both have is only removed by a rollback from the one in use
  while both stay; the other copy is named. A Node from winget or by hand keeps its packages elsewhere, and a list says
  nothing of those.
- **A folder that is a link** (a junction) and is pointed elsewhere between two runs: nix-win knows a file by its path, so an undo
  looks in the new folder. The file in the old one stays as nix-win wrote it, and if the new one has a file with the very same
  contents, that gets the original.
- **A service that someone disabled** isn't started again by an undo. One that runs or not as an earlier config asked stays so
  when the next one no longer says whether it runs, until the service leaves the config. One that nix-win stopped, whose
  state Windows hides from win-rebuild and whose administrator's step told no end, isn't started again either.
- **An edit of what nix-win set back itself.** When a config asks for just what was there before nix-win, nix-win has
  nothing there any more, whatever it wrote before. What someone then makes of it is replaced like anything else that
  nix-win never wrote, and an undo brings it back. Not so for a file or a shortcut, which stops the switch.
- **A feature that waits for a restart of Windows** to go off may read as absent until then. A `restore` before that restart
  leaves it off and says so.
- **A kill while nova-nix works,** in the moment between its write and win-rebuild's, leaves the original at a value that the
  config dropped and someone else had changed. What they had set is then only in `replaced/`.
- **A task made again after a run without an end.** An undo or an apply that told no end may have deleted nix-win's own task,
  or may never have made it. A task without nix-win's mark that is there then counts as someone else's: the switch is
  refused until it is renamed or deleted, and an undo leaves it.
- **`--force` and nova-nix's files:** a file that someone edits between win-rebuild's last look and nova-nix's write is replaced
  too when another one needs `--force`. nova-nix keeps it and says where.
- **A record of nova-nix that has another form** than the pinned one's, or none: what someone changed of its settings then
  stops the switch as a file does, and `--force` replaces it without a copy.
- **The mouse.** Of `HKCU\Control Panel\Mouse`, nova-nix also puts `MouseSpeed`, `MouseThreshold1` and `MouseThreshold2` in
  force, but only when it writes them. One that someone changed and that the config still asks for is written back by
  win-rebuild, so nova-nix has nothing left to do: the switch lists it as set again, but the mouse keeps the user's choice
  until the next sign-in. No option of ours sets these, only a raw registry value.
- **`restore` and nova-nix:** `nova-nix pc remove` leaves what someone changed and fails, so `restore` ends as partial and
  names it.
- **A shell or file manager value** that another program set to just what nix-win has there is put back as nix-win's.

## The plan

`plans/<hash>/plan.json`, beside `pc.json` (the user's part in nova-nix's `pc-1` form) and `files/<sha256>`:

```json
{
  "version": 1,
  "user": { "name": "danny", "home": "C:/Users/danny" },
  "entries": [
    { "kind": "file", "level": "home", "option": "home-manager.users.danny.home.file.\".hello\"",
      "needsAdmin": false, "value": { "path": ".hello", "text": "Hello\n" } }
  ],
  "notes": ["what the config sets that is left out"]
}
```

The folder's name comes from `plan.json` and from how the appliers split it, so a kind that moves to nova-nix
gets a new folder. A folder that is there already is compared with what this run would write, and mended.
`own_part` refuses a plan that other appliers split.

Raise `PLAN_VERSION` in `plan.rs` and `version` in `modules/system/plan.nix` together, for any change that an
older `win-rebuild` would read wrongly. Any other version is refused.

| Kind | `value` in the plan | Applied by |
|---|---|---|
| `file` | `path` below the profile or in full, and `text` or `sha256` | nova-nix; win-rebuild outside the profile |
| `variable` | `name`, `value`, `expand` | nova-nix |
| `pathEntry` | `entry` | nova-nix |
| `registry` | `key`, `name`, `value` | nova-nix below HKCU, where it can; win-rebuild the rest |
| `service`, `scheduledTask`, `optionalFeature`, `removeApp`, `hibernate`, `machineVariable`, `machinePathEntry`, `activationScript`, `startup`, `fileManager`, `shortcut`, `taskbar` | the setting of that name in `crates/nix-win-system` | win-rebuild |
| `package` | `name` from nixpkgs, and the Scoop `app` | win-rebuild, with Scoop's apps |
| `scoop`, `winget`, `npm` | `settings`, or one `app` | win-rebuild, each manager as a whole |
| `editorExtension` | `editor` (`vscode`, `cursor`, ...), `profile`, `id`, `version` | nobody yet: listed as not implemented |

`startMenu.shortcuts` becomes a `shortcut` right below `Programs` in the Start menu. The shortcuts that Scoop makes are in its
folder `Scoop Apps`, and Scoop writes them again at each update, so a name with a folder in it is refused. The plan has the
usual folder below the profile. If Windows has the Start menu elsewhere, such as with redirected folders, the shortcut goes
there. A pin of it in `taskbar.pins` has to name that place.

## Add a kind

1. **Nix:** one file in `modules/system` or `modules/home` declares the options and adds to
   `nix-win.plan.entries` with `lib.nixWin.entry { kind; option; value; needsAdmin; }`. Use
   `nix-win.plan.errors` for what can't work and `nix-win.plan.notes` for what is left out.
2. **Rust:** implement `Applier` (`kinds/mod.rs`). `prepare` checks a value and may split the entry; `target`
   names what it sets, so that two options can't set the same thing. If nova-nix can apply it, `pc_change` gives the
   change; otherwise `own` gives a `Setting` of `crates/nix-win-system`, and the switch reads, compares, saves, applies
   and undoes it. `Own::NotApplied` is for what can't be applied yet: `build` lists it, and `switch` leaves it out.
   A kind whose `value` already is that of a `Setting` only needs its name in `KINDS` in `kinds/setting.rs`.
   A new kind of `Setting` implements `Kind`. If one form of it leaves out something that another writes, that is a
   part: give it in `parts`, with `is_wanted: None` where it isn't asked for, and in `copy_parts`.
   `Record::begin_undo` matters only to a kind whose undo passes through a state that is neither the original nor what was
   applied, such as a service that is `manual` for a moment to be started. Such a kind also needs `after_lost_undo`.
3. **Register** it with `Appliers::register`. An applier in a crate that depends on `nix-win-core` is registered in
   `win-rebuild`'s `main.rs`. One that wraps a crate without that dependency can go in `kinds/`, registered in
   `Appliers::standard`.

## Apps

A package manager gets one entry with `settings` (cleanup, buckets, data to keep) and one for each `app`. What
happens to one app depends on all of them, so they don't go through `Applier`: `Wanted::of_plan` collects them,
and `Packages` compares and applies them, and `packages/of_a_switch.rs` does that for the engine. `kinds/package.rs` only lets
their entries into a plan.

- **In each command.** `dry-activate`, `check` and `switch` list every app that is installed, updated, held, unheld or
  removed, before anything changes, with "and delete its saved data" where Scoop's `zap` does that. `status` shows the same
  for the current generation, and what is held or left on purpose even when all is as it should be.
- **What goes.** With `cleanup` at its default `none` a switch removes no app and doesn't mention those that aren't declared.
  Two exceptions: `winget.absent` removes the apps it names also then, and what goes with a Node goes also then (see below).
  With `uninstall` or `zap` it removes all of them of that manager, also those from before nix-win, except when no app is
  declared. Scoop keeps what Scoop itself or a declared app needs, and what is held, global or running. It looks again right
  before each removal: an app that another one needs by then stays with its data and is named, also when that can't be read.
  What counts is the version that is linked. An older one tells what an app needs only when nothing is linked, or when the
  plan found an unfinished update there and it still is one. An install that never ended needs nothing.
  When Scoop's manifest of an app that stays is damaged, no app is removed until you repair it. The message says how: copy
  `buckets\<bucket>\bucket\<app>.json` to `apps\<app>\current\scoop-manifest.json`, in the version that is
  installed. nix-win can't check that: with a newer one, a cleanup may remove what the installed version still needs.
  `scoop uninstall` fails for such an app if it has saved data. An undeclared app whose install never finished is named at
  each cleanup until its folder is gone.
  A `manifest.json` counts as Scoop's only beside an `install.json` and without a `scoop-install.json`, as an older Scoop
  left them. Else it is a file of the app itself.
- **Only what was listed goes.** An app that is to go and is found only during the run stays and is named, and the next
  switch lists and removes it. That is so for cleanup, `winget.absent` and a rollback, when npm comes with the switch, when
  winget's terms are accepted in it, or when an app came since the list. Declared apps that are found late are installed and
  updated all the same; the list says that they come later.
- **Each Node of Scoop's has npm packages of its own,** in `persist\<node>\bin`, and they go with it (`packages/nodes.rs`). The
  list has a line for each of them, declared or not: deleted with `zap`, else out of use with their files kept. When another
  Node comes, npm is compared again after Scoop's step, with that Node's npm, and the declared packages are installed there
  in the same run. That is also so in a rollback, and when the other Node comes beside the first: Scoop puts the last one
  first in the Path. The old Node stays, with its packages, when the new one didn't come, and when its packages can't be
  listed or it has one that wasn't listed. If they can't be listed at any switch, each ends as partial and says that
  `scoop uninstall <node>` removes it. When the new Node didn't come, by what Scoop's step reported, the
  declared packages are installed and updated in the npm that is there. What a failed install left of a Node is never used
  for npm. The old Node also stays when the one that stays couldn't be updated. The records tell which packages were there before, so a rollback takes none of
  those, and names each that a `zap` deleted.
- **Each npm runs with its own Node first in the Path,** whatever the terminal has there, because the install scripts of a
  package run the first `node` in it. npm 12 blocks those scripts unless the user's npm settings allow them (`allow-scripts`),
  and then says that the install worked. nix-win doesn't change that setting: it names the app as a problem once, with the
  command that runs the scripts for that global folder, in PowerShell or cmd. It asks for a new terminal, since the scripts
  need Node in the Path. The app counts as installed, so the next run doesn't repeat it. The names of the packages come from
  npm's own line below its warning; if they can't be read, the problem says so.
- **A failure** doesn't stop the other apps or the settings. The switch ends as partial and names the app, and the next one
  tries again. Until a run did all that a generation asks of the apps, `State::apps_since` keeps the records from before it
  for the next rollback, so an app that couldn't be uninstalled isn't forgotten.

- **Buckets** are flake inputs. `call-flake.nix` gives each input `nixWinBucket`, the URL without its login and
  the commit, straight from `flake.lock`. So the build doesn't fetch a bucket.
- **Names.** `modules/home/packages.nix` turns a `home.packages` entry into a Scoop app with `scoop.names`, then
  `data/scoop-names.nix`. A package in neither stops the build. One such as `nodejs_22` goes by that name and not
  by its `pname`; `modules/system/nixpkgs.nix` notes it on the package. After an overlay such as
  `nodejs = prev.nodejs_22`, the version tells which one it is. The version is lost where the attribute's name
  isn't the `pname` with digits, as with `jdk21`, whose `pname` is `openjdk`, and for a package from a second nixpkgs.
- **Versions** of winget and npm apps are in the user's file that `nix-win.versionsFile` names.
  `win-rebuild update-versions` writes the newest ones there; a build only reads it. An app that updates itself
  needs one too, for its first install. One from msstore has none.
- **Tokens** for a private bucket stay in the file that `scoop.tokenFiles` names. The plan holds its path only.
- **Planned, seen or unknown.** What a run plans, and what can't be read, never counts as what is on the PC. npm is
  unknown until Scoop has installed Node, so a dry run lists no removals for it.
- **Rollback.** `apply` gives an `AppRecord` of the apps that came and went, to keep with the generation. A rollback
  gets the records since the older generation, and removes only what nix-win was seen to install in that time.
  For Scoop and npm that is an app that was missing right before its own install ran, by a read that would have
  shown it, and there right after (`AppRecord::note_installed`). For npm the record also has the global folder
  (`npmFolders`), with links followed and `current` in place of the version of a Node that this leads to. Any other version
  keeps its own path. For Scoop it has the root folder (`scoopRoots`). A rollback removes an app only from that folder or
  that Scoop, so one of the same name in another Scoop stays, also after you moved Scoop's folder. It leaves and names a
  copy in another one, and one whose record has no folder. A package that a change of Node installed again keeps its owner
  (`Fate::Moved`). A rollback leaves and names an app of which that isn't known, such as after a killed run or a failed read,
  and one that winget installed beside another.
  It also names each app that a cleanup removed since and that the older generation doesn't declare: nix-win doesn't
  install that one again. winget doesn't tell if a failed install left something, so an app of winget's is only named if
  winget doesn't list it now. Scoop rollbacks omit the purge flag. Other uninstallers control what happens to their app data.
- **Whose a winget app is.** winget can miss an app that is installed until it runs that app's installer over it.
  So `winget/windows.rs` reads Windows' own lists right before and after each install: the Uninstall keys and
  the Store apps. An app is nix-win's only when its entry is new, no other entry went, and none from before has
  the same folder, the same uninstall program or a name that may be the same. winget only says which entry an id
  has. Any doubt leaves the app: a list that can't be read, a failed install, a restart, a killed run, or a
  record without this proof. msiexec and programs in Windows' own folder say nothing of whose an app is.
  - Too careful: a dependency that replaces its older entry during an install makes that app count as in doubt,
    and so does an uninstall program that several apps share, as Steam's games do.
  - Not seen: a copy in no list, such as an unpacked one; an old entry that stays beside a new one with another
    name, unless both have the same folder or uninstall program, written alike; an app that comes by hand while an
    install runs; and one that was removed and installed again by hand while no switch looked. A font has no
    entry, so it always stays. An app that came beside another is named only if winget has an id for it by the
    end of the run. If another copy of a winget app appears later with the same id, a rollback may not be able to tell the
    copies apart, and winget chooses which one goes.
- **Scoop's downloads.** A cached file saves a download only if it has the hash of the locked manifest. An app
  without a download for this PC is a problem in the plan. A need named with its bucket moves the app there.
- **The lock.** A `Session` has one `RunLock`, in its `Managers`. Whoever looks at the apps or changes them holds it.
- **winget** gets `--accept-source-agreements` only from `apply`. Its cleanup leaves what Scoop installed, which
  `winget/origin.rs` finds out. An app whose version or origin is unknown stays. Cleanup removes none while the
  version of a declared one is unknown; an app declared absent, or that a rollback removes, goes all the same.
  Its export leaves some apps out, and `--exact` minds case, so records keep an id as winget has it.
  Cleanup can't tell that an app is there because another one needs it: declare such an app.
