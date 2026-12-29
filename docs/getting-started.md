# Getting started

nix-win brings a Windows PC to the state that a Nix flake describes, as nix-darwin does for a Mac. The system options
look like nix-darwin's, and the user's part is Home Manager itself.

**So far a switch has only run in tests**, in folders and registry keys made for them. No PC has been set up with nix-win
yet, and `install.ps1` has only run with stand-ins for the programs it installs. Read the dry run before you say yes, and
make a restore point first.

You need Windows 11 on x64, one user, and a second machine with Nix (Linux, macOS or WSL) to write `flake.lock`.

## 1. Write a flake

Put it in a Git repo, with `flake.nix` at the top:

```nix
{
  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    home-manager.url = "github:nix-community/home-manager";
    home-manager.inputs.nixpkgs.follows = "nixpkgs";
    nix-win.url = "git+https://forge.solivan.dev/nightconcept/nix-win";
    nix-win.inputs.nixpkgs.follows = "nixpkgs";
    nix-win.inputs.home-manager.follows = "home-manager";

    # Each Scoop bucket is an input, so that flake.lock fixes the versions of its apps.
    scoop-main.url = "github:ScoopInstaller/Main";
    scoop-main.flake = false;
  };

  outputs = { nix-win, ... }@inputs: {
    # The name of the PC.
    windowsConfigurations.desk = nix-win.lib.windowsSystem {
      specialArgs = { inherit inputs; };
      modules = [ ./desk.nix ];
    };
  };
}
```

`desk.nix` describes the PC. The user's name has to be the name of your profile folder below `C:\Users`:

```nix
{ inputs, ... }:
{
  system.stateVersion = 1;
  system.defaults.explorer.showFileExtensions = true;

  scoop.enable = true;
  scoop.buckets.main = inputs.scoop-main;
  scoop.apps = [ "main/7zip" ];

  home-manager.users.me = { pkgs, ... }: {
    home.stateVersion = "26.11";
    home.packages = [ pkgs.ripgrep ];
    programs.git.enable = true;
    programs.starship.enable = true;
    programs.powershell.enable = true;
  };
}
```

On the machine with Nix, run `nix flake lock` in the repo and commit `flake.lock`. win-rebuild reads that file and
never writes it.

[Options](options.md) lists what else there is.

## 2. Set up the PC

Download `install.ps1` from the newest [release](https://forge.solivan.dev/nightconcept/nix-win/releases). Take it from
there and not from the source: the released one names its `win-rebuild.exe` and the hash that file must have. The release
page shows the hash of `install.ps1` itself, to compare with `Get-FileHash install.ps1`.

Open Windows PowerShell as yourself, not as administrator, in the folder with the download:

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Flake https://example.com/me/dotfiles -HostName desk
```

Your PC needs a normal window for this. In Windows Sandbox, and with UAC turned off, every window is an administrator's, and
`install.ps1` doesn't run there. If Windows says that scripts are disabled although you typed the line above, a policy of your
organization blocks them: ask who manages the PC.

| Parameter | Is |
|---|---|
| `-Flake` | The address of the repo. One with a login, a `?` or a `#` is refused, since it can hold a secret. Git asks for a login; `git@` of an SSH address is fine |
| `-HostName` | The name below `windowsConfigurations`. Without it, the name of the computer, in capitals or not |
| `-Folder` | Where the repo goes. Without it, a folder with the repo's name in your profile. In quotes, write it without a backslash at its end |
| `-KeySetup` | A PowerShell script in the repo that sets up your keys, such as `scripts\keys.ps1`. It runs once, before win-rebuild, with the `gpg` that comes with Git |
| `-Update` | Only installs or updates win-rebuild |

It does these steps, and skips each one that is done:

1. PowerShell 7, Git and the Visual C++ runtime, with winget. Windows may ask for permission for each.
2. Scoop, with its own installer at a fixed version and hash. That installer clones the newest Scoop and its `main` bucket
   from GitHub, and nothing checks a hash of those. Scoop goes to the folder in the variable `SCOOP`, else to `root_path`
   in Scoop's `config.json`, else to `scoop` in your profile.
3. The clone of your repo, with the line ends as they are in the repo.
4. Your key setup, if you named one.
5. `win-rebuild.exe` in `%LOCALAPPDATA%\Programs\nix-win`, which it adds to your Path.
6. The list of what a switch would change. It asks, and switches only when you type `yes` or `y`.

winget gives the newest version of the programs in step 1 and checks them against its own catalogue.

When it stops, it says at which step and why. Fix that and run the same command again. Only one `install.ps1` of yours runs at a
time, and a new one also refuses while the Scoop installation or the clone of a killed one still runs. Each user has a lock of their
own, so two users setting up one Scoop folder at the same time isn't supported. A helper that a killed one left running can keep
the new one out too. Signing out of Windows ends it for certain. What a stop can leave:

- **Half a Scoop.** The next run stops, and names the folder and what is missing in it. It never moves or deletes a Scoop folder,
  since it can't know whose files are in it. Look for files of yours, also in its `persist` folder, where Scoop keeps the settings
  and data of your apps. Then rename the folder and run the command again. If only the last bit is missing, the entry in your Path or
  `root_path` in Scoop's `config.json`, the next run adds it. If `scoop` is missing only in Git Bash, run `scoop update` in PowerShell.
- **Half a clone,** in `<folder>.nix-win-partial-<letters>`, only when the run was killed. You can delete it.
- **A newer win-rebuild than this `install.ps1` knows.** The setup stops before it installs anything, since only the file
  itself says what it is. Take the `install.ps1` of that release. If there is none, such as for one that you built yourself, keep a copy of
  `win-rebuild.exe` in another folder and delete it. The setup then installs its own, older one, which may not read what the newer
  one wrote down.

## 3. Change something

Open a new terminal, edit the config, and in the folder of the flake:

```powershell
win-rebuild dry-activate --flake .#desk   # lists every change, and makes none
win-rebuild switch --flake .#desk         # makes them
```

`--flake .` is the default, and without `#desk` win-rebuild takes the name of the computer. The first run downloads nixpkgs
and takes some minutes.

A switch asks for administrator rights at most once, when a change needs them. Explorer restarts only when a change
needs it and no folder window is open.

| Command | Does |
|---|---|
| `win-rebuild build` | Evaluates the config and writes its plan |
| `win-rebuild check` | The same, and compares the plan with the PC. It fails if a switch wouldn't start |
| `win-rebuild dry-activate` | Lists every change that a switch would make |
| `win-rebuild switch` | Brings the PC to the config |
| `win-rebuild status` | Shows what is no longer as the current generation wants it |
| `win-rebuild update-versions` | Writes the newest winget and npm versions to your versions file |
| `win-rebuild --list-generations` | Lists the generations |
| `win-rebuild --rollback` | Goes back one generation |
| `win-rebuild --switch-generation 3` | Goes to generation 3 |
| `win-rebuild restore` | Puts back what nix-win set, [as far as that is possible](undo.md#what-cant-be-put-back). Apps stay |

`build`, `check`, `dry-activate`, `switch` and `update-versions` take `--flake`, and `--show-trace` to see every step that
led to an evaluation error.

[Undo and repair](undo.md) explains the last ones, and what to do when a switch stops.

## Update

**Your apps** move when their lock moves:

- Scoop apps, Home Manager and nixpkgs: `nix flake update` on the machine with Nix.
- winget and npm apps: `win-rebuild update-versions` on the PC. It installs nothing.

Then switch. If Scoop can no longer download the locked version of an app, the installed one stays, the rest goes on, and
the switch names the app at the end.

**win-rebuild:** download `install.ps1` of the newer release and run

```powershell
powershell -ExecutionPolicy Bypass -File .\install.ps1 -Update
```

If win-rebuild is running, this stops and changes nothing: wait until it is done. A win-rebuild that says it is newer than this
release stays; `install.ps1` can't check that one's hash. Update the `nix-win` input of your flake at the same time, since the two have to understand each other's
plan. win-rebuild says so when they don't.
