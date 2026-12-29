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

Look at `win-rebuild status` afterwards. If it still lists "what nova-nix set", someone edited a file that nix-win wrote. `restore`
then names that file and ends only in part, however often you run it. To finish it, copy the file to another place, run
`win-rebuild switch --force` with your last config, and then `win-rebuild restore` again.

When `status` says that no generation is current and lists nothing else:

1. Look into `%LOCALAPPDATA%\nix-win\state\replaced`. It has the only copies of what someone had edited and a switch replaced,
   with `--force` or when it set a setting again. Move what you want to keep to another place.
2. Delete `%LOCALAPPDATA%\nix-win`. Never do that before the restore: what was there before nix-win is written down in it.
3. Delete `%LOCALAPPDATA%\Programs\nix-win` and its entry in your Path.
4. `%LOCALAPPDATA%\nova-nix` stays too. nova-nix keeps its own record there, and copies of files that it replaced. Look
   through it for files of yours before you delete it.

Scoop and its apps aren't part of this. If you also delete a Scoop folder, look into its `persist` folder first: Scoop keeps the
settings and data of your apps there.

## When a switch stops

**It didn't start.** The message says "nothing was changed" and why.

- *These are no longer as nix-win left them*: someone edited a file that nix-win wrote. Put the edit in the config, or run the
  command again with `--force` to replace the file. A copy is kept in `%LOCALAPPDATA%\nix-win\state\replaced`, and the message
  says where. It is the only one. Settings such as registry values don't stop a switch: they are set again and listed.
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
