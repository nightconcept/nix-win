# Undo and repair

nix-win writes down what was there before it first set something. That is what an undo puts back, however many switches
came in between. `win-rebuild restore` and rollbacks have only run in tests so far.

## What can't be put back

| What a switch did | Afterwards |
|---|---|
| Removed a Store app (`windows.removeApps`) | The app and its data are gone, and new users of the PC don't get it. Neither a rollback nor `restore` changes that. Get the app from the Store again if you want it |
| Uninstalled an app | A rollback installs it again if the older generation has it; `restore` doesn't. Data that the uninstaller deleted is gone. Many winget and Windows uninstallers delete some |
| Uninstalled a Scoop app with `"zap"` | Its folder in `persist` is gone |
| Ran a script of yours | What the script did stays |

Save what you need before such a switch. The dry run names every app that goes.

## Take something out of the config

| You drop | The next switch |
|---|---|
| A registry value, variable, service, feature or another setting | Puts back what was there before nix-win |
| A file | Deletes it, or puts back the file that was there |
| A task that nix-win made | Deletes it |
| An app, with `cleanup = "none"` | Leaves it installed |
| An app, with `"uninstall"` or `"zap"` | Uninstalls it; `zap` also deletes its saved data |
| A name in `windows.removeApps` | Changes nothing: the app stays away |

A setting that you or a program changed since stays as it is, and the switch names it.

## The taskbar pins from before nix-win

When `taskbar.pins` goes, by a switch, a rollback or `restore`, the pins from before nix-win come back. If you pinned or unpinned
something since, or an app changed one of their shortcuts, what is there now stays. Then the pins from before are in a folder in
`%LOCALAPPDATA%\nix-win\state\replaced` whose name ends in "the taskbar pins", and the message names it. On newer builds of Windows
this may be so each time. To get them back:

1. Close every folder window.
2. Run the command in `How to get these pins back.txt`, which is in that folder. It restarts Explorer.

## Go back to an older generation

Each new config that you switch to is a generation. `win-rebuild --list-generations` lists them,
`win-rebuild --rollback` goes back one, and `win-rebuild --switch-generation 3` goes to that one.

- A rollback sets the files, settings and apps of that generation, at its versions.
- It removes an app only if nix-win installed it since, and it doesn't delete the app's saved data on purpose. A winget or
  Windows uninstaller may still do that.
- It names what it leaves because nix-win can't tell whose it is.
- It changes neither your flake nor `flake.lock`. The next `switch` goes to the config again.

## Take nix-win off the PC

`win-rebuild restore` puts back what nix-win set, except [what can't be put back](#what-cant-be-put-back). The apps stay
installed. What someone changed since stays too and is named.

If it stops at a line with "these stay as they are", someone changed a file, a registry value or a variable that nova-nix had set
for nix-win. The lines below that name each one and say why it stays. Where the reason is another one than a change, remove that
reason and run `win-rebuild restore` again. Changes stay however often you run it. To give those up:

1. Copy each file in that list that you want to keep to another place, and write down the values.
2. Look at what nova-nix would put back. The folder has the version of nova-nix in it; take the highest, or that of your
   `win-rebuild` if you went back to an older one:

   ```powershell
   $nova = "$env:LOCALAPPDATA\nix-win\nova-nix\<version>\nova-nix-windows-x64\bin\nova-nix.exe"
   & $nova pc remove --force --dry-run
   ```

   This is all that nova-nix has set for you, also what you set with a `nova-nix pc` command of your own. If the list is right:

   ```powershell
   & $nova pc remove --force
   ```

   It keeps a copy of a changed file in `%LOCALAPPDATA%\nova-nix\pc\originals` and says so. Of a changed value it keeps none.
3. Run `win-rebuild restore` once more, so that nix-win knows too that nothing is left.

This installs no app and runs no script of yours. `win-rebuild switch --force` would do both, since it is a whole switch.

When `win-rebuild status` says that no generation is current and lists nothing else, look for files of yours before you delete
anything. The only copies of what someone had changed and nix-win replaced are in two folders:

| Folder | Has |
|---|---|
| `%LOCALAPPDATA%\nova-nix\pc\originals` | Files in your profile, which are nearly all files of Home Manager. Their names there are numbers, such as `7-2` |
| `%LOCALAPPDATA%\nix-win\state\replaced` | Files in other places, settings, and [the first taskbar pins](#the-taskbar-pins-from-before-nix-win) |

1. Move what you want to keep out of both.
2. Delete `%LOCALAPPDATA%\nix-win`, and `%LOCALAPPDATA%\nova-nix` if you don't use nova-nix yourself. Never do that before the
   restore: what was there before nix-win is written down in them.
3. Delete `%LOCALAPPDATA%\Programs\nix-win` and its entry in your Path.

Scoop and its apps aren't part of this. If you also delete a Scoop folder, look into its `persist` folder first: Scoop keeps the
settings and data of your apps there.

## When a switch stops

**It didn't start.** The message says "nothing was changed" and why.

- *These are no longer as nix-win left them*: someone edited a file that nix-win wrote. Put the edit in the config, or run the
  command again with `--force` to replace the file. A copy is kept, and the message says where: of a file in your profile in
  `%LOCALAPPDATA%\nova-nix\pc\originals`, else in `%LOCALAPPDATA%\nix-win\state\replaced`. It is the only one. Settings
  such as registry values don't stop a switch: they are set again and listed.
- *The config no longer has them*: the edited file was also dropped from the config. To keep yours, copy it, switch with
  `--force`, and put it back.
- *flake.lock doesn't match flake.nix*, or *doesn't exist*: run `nix flake lock` on the machine with Nix.
- *This config is for ...*: the name below `home-manager.users` isn't yours, or its profile folder isn't.

**It ended only in part.** Everything that worked stays, and the end of the output lists what failed. Fix that and run the command
that the output names. It goes on from there, also when you declined the administrator prompt. After a crash or Ctrl+C,
`win-rebuild status` names the command.

**Another run is at work.** Only one win-rebuild changes the PC at a time. A new one waits and says so. An
administrator's step can go on for a while after its window is closed.

**An app fails.** The other apps and the settings go on. Look at the app's own message. `scoop`, `winget` or `npm` can
repair it by hand, and then you switch again.

**Something waits for Explorer.** Close every folder window and switch again.

**A download has the wrong hash.** Nothing of it is used. Try again later. If it stays so, the file at that address changed:
don't go around the check.

**nova-nix can't be downloaded.** Each release of nix-win has a copy of its zip. Unpack it in
`%LOCALAPPDATA%\nix-win\nova-nix\<version>`, so that `nova-nix-windows-x64` is directly in that folder.

**Windows Defender blocks win-rebuild.exe.** The program isn't signed, and Defender sometimes guesses wrong about such
programs. First compare the hash of the file with `SHA256SUMS` of its release. If it is the same, report it to
[Microsoft](https://www.microsoft.com/en-us/wdsi/filesubmission) and as an issue here.

How all this works inside: [architecture](architecture.md).
