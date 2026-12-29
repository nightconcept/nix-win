//! Runs the real nova-nix with the inputs `example/flake.lock` pins. `just e2e` runs it; the first
//! run downloads nixpkgs. Everything it does to this PC is in nix-win's cache folder.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use nix_win_core::nar::{Dir, Node, nar_hash};
use serde_json::{Value, json};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn win_rebuild(command: &str, flake: &str) -> Output {
    let output = Command::new(env!("CARGO_BIN_EXE_win-rebuild"))
        .args([command, "--flake", flake])
        .output()
        .unwrap();
    assert!(!Path::new(r"C:\nix").exists(), "an evaluation made C:\\nix");
    output
}

fn succeeded(output: &Output) -> String {
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{errors}");
    String::from_utf8(output.stdout.clone()).unwrap()
}

fn plan_of(flake: &str) -> Value {
    plan_at(&succeeded(&win_rebuild("build", flake)))
}

fn plan_at(path: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path.trim()).unwrap()).unwrap()
}

fn value_of<'a>(plan: &'a Value, field: &str, wanted: &str) -> &'a Value {
    let entries = plan["entries"].as_array().unwrap();
    entries
        .iter()
        .map(|entry| &entry["value"])
        .find(|value| value[field] == wanted)
        .unwrap_or_else(|| panic!("no {field} {wanted} in {plan:#}"))
}

fn flake_with(home: &str) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let nix_win = dir.path().join("nix-win");
    copy(&repo().join("lib"), &nix_win.join("lib"));
    copy(&repo().join("modules"), &nix_win.join("modules"));
    copy(&repo().join("data"), &nix_win.join("data"));
    std::fs::copy(repo().join("flake.nix"), nix_win.join("flake.nix")).unwrap();
    for name in ["flake.nix", "flake.lock"] {
        let text = std::fs::read_to_string(repo().join("example").join(name)).unwrap();
        let text = text
            .replace("path:..", "path:./nix-win")
            .replace("\"path\": \"..\"", "\"path\": \"./nix-win\"");
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    std::fs::write(dir.path().join("home.nix"), home).unwrap();
    let flake = format!("{}#example", dir.path().display());
    (dir, flake)
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let target = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy(&path, &target);
        } else {
            std::fs::copy(&path, &target).unwrap();
        }
    }
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn the_example_builds_and_its_changes_are_listed() {
    let flake = format!("{}#example", repo().join("example").display());
    let output = win_rebuild("build", &flake);
    let notes = String::from_utf8_lossy(&output.stderr);
    let note = "home.packages has starship, git, which nothing installs";
    assert!(notes.contains(note), "{notes}");
    let plan = plan_at(&succeeded(&output));
    let text = |path| value_of(&plan, "path", path)["text"].as_str().unwrap();
    assert_eq!(text(".hello"), "Hello from Windows, example.\n");
    assert_eq!(
        text(".config/git/config"),
        "[init]\n\tdefaultBranch = \"main\"\n\n[user]\n\temail = \"example@example.com\"\n\tname = \"Example\"\n"
    );
    assert_eq!(
        text(".config/starship.toml"),
        "add_newline = false\n\n[character]\nsuccess_symbol = \"[❯](green)\"\n"
    );
    assert_eq!(value_of(&plan, "name", "EDITOR")["value"], "code --wait");

    let changes = succeeded(&win_rebuild("dry-activate", &flake));
    for part in ["nothing was changed", "starship.toml", "EDITOR"] {
        assert!(changes.contains(part), "{part} in {changes}");
    }
    succeeded(&win_rebuild("check", &flake));
}

// nova-nix's dry run ends with exit code 0 then.
#[test]
#[ignore = "needs the network and nixpkgs"]
fn what_nova_nix_refuses_stops_a_switch_before_it_starts() {
    let (_dir, flake) =
        flake_with(r#"{ home.stateVersion = "25.05"; home.file."AppData".text = "x"; }"#);
    let changes = succeeded(&win_rebuild("dry-activate", &flake));
    let (_, why) = changes.split_once("A switch wouldn't start").unwrap();
    assert!(why.contains("the file AppData: "), "{changes}");
    let refused = win_rebuild("check", &flake);
    assert!(!refused.status.success(), "{changes}");
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn every_source_of_a_file_is_read() {
    let (dir, flake) = flake_with(
        r#"
        { lib, pkgs, inputs, ... }:
        {
          home.stateVersion = "26.11";
          home.file = {
            "folder".source = ./folder;
            "D:/nix-win-example/outside".text = "out\n";
            "from-input".source = "${inputs.nixpkgs}/lib/minfeatures.nix";
            "off" = { enable = false; text = "x"; };
          };
          xdg.configFile = {
            "a.json".source = (pkgs.formats.json { }).generate "a.json" { b = [ 1 null ]; };
            "a.toml".source = (pkgs.formats.toml { }).generate "a.toml" { b.c = "é"; };
            "a.ini".source = (pkgs.formats.ini { }).generate "a.ini" { b.c = 1; };
            "a.yaml".source = (pkgs.formats.yaml_1_2 { }).generate "a.yaml" { b = [ "no" 1 ]; };
          };
          home.file.".run" = { text = "x"; executable = true; };
          home.file.".shell".source = pkgs.writeShellScript "shell" "echo hi";
          home.file.".checked".source =
            (lib.hm.generators.mkDAGOrderedTomlFormat { inherit pkgs; schema = "/s.json"; }).generate "c" { a = 1; };
          home.sessionPath = [ "$HOME/bin" ];
          home.activation.off = lib.mkIf false (lib.hm.dag.entryAnywhere "x");
          systemd.user.services.off = lib.mkIf false { Unit.Description = "x"; };
          systemd.user.timers = lib.mkMerge [ (lib.mkIf false { off.Unit.Description = "x"; }) ];
          launchd.agents.off = { enable = lib.mkIf false true; config = lib.mkIf false { }; };
          launchd.agents.disabled = { enable = false; config.ProgramArguments = [ "/bin/x" ]; };
          home.sessionVariablesExtra = lib.mkIf false "x";
          xresources.properties.a = 1;
          programs.kitty = { enable = true; settings.a = 1; };
        }
        "#,
    );
    std::fs::create_dir_all(dir.path().join("folder/empty")).unwrap();
    std::fs::write(dir.path().join("folder/raw"), "a\r\nb").unwrap();
    let system = std::fs::read_to_string(dir.path().join("flake.nix")).unwrap();
    let version = "system.stateVersion = 1;";
    let system = system.replace(version, &format!("{version} scoop.apps = [ \"main/x\" ];"));
    std::fs::write(dir.path().join("flake.nix"), system).unwrap();

    let output = win_rebuild("build", &flake);
    let notes = String::from_utf8_lossy(&output.stderr);
    for part in [
        "home.file.\".run\".executable does nothing",
        "xdg.configFile.\"kitty/kitty.conf\".onChange is Bash, so it doesn't run",
        "the folder folder/empty is empty",
        "scoop.apps does nothing, since scoop.enable is false",
        "home.file.\"C:/Users/example/.Xresources\".onChange is Bash, so it doesn't run",
    ] {
        assert!(notes.contains(part), "{part} in {notes}");
    }
    let plan = plan_at(&succeeded(&output));
    let text = |path| value_of(&plan, "path", path)["text"].as_str().unwrap();
    assert!(text(".config/kitty/kitty.conf").contains("\na 1\n"));
    assert!(text(".shell").ends_with("\necho hi\n"));
    assert_eq!(text(".checked"), "a = 1\n");
    assert_eq!(
        text(".config/a.json"),
        "{\n  \"b\": [\n    1,\n    null\n  ]\n}\n"
    );
    assert_eq!(text(".config/a.toml"), "[b]\nc = \"é\"\n");
    assert_eq!(text(".config/a.ini"), "[b]\nc=1\n");
    assert_eq!(text(".config/a.yaml"), "\"b\":\n  - \"no\"\n  - 1\n");
    assert_eq!(text("D:/nix-win-example/outside"), "out\n");
    assert!(value_of(&plan, "path", "folder/raw")["sha256"].is_string());
    assert!(value_of(&plan, "path", "from-input")["sha256"].is_string());
    assert_eq!(
        value_of(&plan, "entry", r"C:\Users\example\bin"),
        &json!({ "entry": r"C:\Users\example\bin" })
    );
    assert!(!plan.to_string().contains("\"off\""));
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn what_windows_cannot_have_stops_the_build() {
    let (_dir, flake) = flake_with(
        r#"
        { lib, pkgs, ... }:
        {
          home.stateVersion = "26.11";
          home.file.".built".source = pkgs.runCommand "built" { } "echo > $out";
          home.file.".input".source = pkgs.runCommand "input" { text = "lower"; } "echo $text | tr a-z A-Z > $out";
          home.file.".check".source = pkgs.writeTextFile { name = "check"; text = "x"; checkPhase = "sed -i s/x/y/ $target"; };
          home.file.".more".source = (pkgs.writeText "more" "x").overrideAttrs (old: { buildCommand = old.buildCommand + "echo y >> $target"; });
          home.file.".hook".source = (pkgs.writeText "hook" "x").overrideAttrs { postHook = "text=y"; };
          home.file.".both" = { text = "x"; source = pkgs.runCommand "both" { } "echo y > $out"; };
          home.file.".toml".source =
            ((lib.hm.generators.mkDAGOrderedTomlFormat { inherit pkgs; }).generate "c" { a = 1; }).overrideAttrs
              (old: { buildCommand = old.buildCommand + "check-jsonschema x; echo b >> $out"; });
          home.file.".tags".source = (pkgs.formats.yaml { tags = true; }).generate "tags" { a = 1; };
          home.file.".lua".source = (pkgs.formats.lua { }).generate "lua" { a = 1; };
          programs.powershell = {
            enable = true;
            functions = { g = "1"; G = "2"; "" = "3"; };
            shellAliases = { "" = "git"; e = "$EDITOR"; none = ""; ls = "ls --color=auto"; cp = "cp -i"; };
          };
          home.file.".mine" = lib.mkIf true { text = "x"; onChange = lib.mkForce "echo x"; };
          xdg.configFile."mine" = { text = "x"; onChange = "echo x"; };
          home.sessionVariablesExtra = "export A=1";
          home.extraBuilderCommands = "echo x";
          home.homeDirectory = lib.mkForce "C:/Users/other";
          home.sessionVariables.PAGER = "${pkgs.less}/bin/less";
          home.activation.mine = lib.hm.dag.entryAnywhere "x";
          systemd.user.services.mine.Unit.Description = "x";
          systemd.user.services.off = lib.mkIf false { Unit.Description = "x"; };
          systemd.user.startServices = false;
          launchd.agents.mine.enable = true;
          startup.mine = { command = "x"; from = "hklm"; };
          startMenu.shortcuts."Scoop Apps/Arke".target = "C:/x.exe";
          shell.fileManager = "arke.exe";
          taskbar.pins = [ "C:/x.txt" ];
        }
        "#,
    );
    let output = win_rebuild("build", &flake);
    assert!(!output.status.success());
    let text = String::from_utf8(output.stderr).unwrap();
    for part in [
        "home.file.\".built\" is made by a build",
        "home.file.\".input\" is made by a build",
        "home.file.\".check\" is made by a build",
        "home.file.\".more\" is made by a build",
        "home.file.\".hook\" is made by a build",
        "home.file.\".both\" is made by a build",
        "home.file.\".toml\" is made by a build",
        "home.file.\".tags\" is made by a build",
        "home.file.\".lua\" is made by a build",
        "programs.powershell.functions has G and g, which are one name",
        "programs.powershell.functions has an empty name",
        "programs.powershell.shellAliases has an empty name",
        "programs.powershell.shellAliases.e is '$EDITOR', which isn't a command",
        "programs.powershell.shellAliases.none is '', which isn't a command",
        "home.file.\".mine\".onChange is Bash",
        "xdg.configFile.mine.onChange is Bash",
        "home.sessionVariablesExtra is Bash",
        "home.extraBuilderCommands is Bash",
        "home.homeDirectory is C:/Users/other, but the profile is C:/Users/example",
        "home.sessionVariables.PAGER: '/nix/store/",
        "use windows.activation.mine",
        "systemd.user.services.mine has no counterpart",
        "systemd.user.startServices has no counterpart",
        "launchd.agents.mine has no counterpart",
        "startup.mine: startup entry mine: a command goes in your own Run key",
        "startMenu.shortcuts.\"Scoop Apps/Arke\" is not a name for a shortcut",
        "the file manager needs the full path of an .exe",
        "it has to name an .exe or a .lnk",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
    assert!(!text.contains("services.off"), "{text}");
    for alias in ["ls", "cp"] {
        let part = format!("shellAliases.{alias} ");
        assert!(!text.contains(&part), "{part} in {text}");
    }
}

fn pwsh(path: &Path, args: &[&str]) -> String {
    let output = pwsh_output(path, args);
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

fn pwsh_output(path: &Path, args: &[&str]) -> Output {
    Command::new("pwsh")
        .arg("-NoProfile")
        .args(args)
        .env("PATH", path)
        .env("PSModuleAnalysisCachePath", path.join("modules"))
        .env_remove("TERM")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

/// Programs whose hooks add their name and arguments to `$order`.
fn fake_programs(dir: &Path) -> PathBuf {
    let fakes = dir.join("fakes");
    std::fs::create_dir(&fakes).unwrap();
    for name in ["starship", "mise", "zoxide"] {
        let hook = format!("@echo $global:order += '{name} %*'\r\n");
        std::fs::write(fakes.join(format!("{name}.cmd")), hook).unwrap();
    }
    fakes
}

const PROFILE: &str = "Documents/PowerShell/Microsoft.PowerShell_profile.ps1";

#[test]
#[ignore = "needs the network, nixpkgs and PowerShell 7"]
fn the_powershell_profile_survives_every_value() {
    let (dir, flake) = flake_with(
        r#"
        { pkgs, ... }:
        {
          home.stateVersion = "26.11";
          home.shellAliases.g = "git";
          programs.powershell = {
            enable = true;
            shellInit = "$global:order = @('init')";
            interactiveShellInit = "$global:order += 'user'";
            functions = {
              "HKLM:" = "'drive'";
              "it's ’[x]" = "param($a) \"‘$a’ 'q'\"";
              gc = "'mine'";
              late = "'here'";
              wrong = "MISTAKE";
            };
            shellAliases = {
              "a' + (exit 9) + '" = "x";
              two = "late # not a comment for the brace";
              args = "Write-Output one";
              hostname = "hostname /?";
              cd = "late";
              open = "late MISTAKE";
            };
          };
          programs.starship.enable = true;
          programs.mise.enable = true;
          programs.zoxide = { enable = true; options = [ "--cmd j" ]; };
        }
        "#,
    );
    let plan = plan_of(&flake);
    let text = value_of(&plan, "path", PROFILE)["text"].as_str().unwrap();
    assert!(!plan.to_string().contains("\"powershell\""));

    let fakes = fake_programs(dir.path());
    let file = dir.path().join("profile.ps1");
    std::fs::write(&file, text).unwrap();
    let profile = file.display();

    let parse = format!(
        "$errors = $null; \
         [void][System.Management.Automation.Language.Parser]::ParseFile('{profile}', [ref]$null, [ref]$errors); \
         \"$($errors.Count) errors\""
    );
    assert_eq!(pwsh(&fakes, &["-Command", &parse]), "0 errors\n");

    let use_it = format!(
        "[Console]::OutputEncoding = [Text.Encoding]::UTF8; . '{profile}'; $global:order; & 'HKLM:'; & \"it's `u{{2019}}[x]\" 1; gc; two; args two; cd; \
         try {{ hostname }} catch {{ \"$_\" }}; [bool](Get-Command wrong, open -ErrorAction Ignore); exit"
    );
    let run = || {
        let output = pwsh_output(&fakes, &["-NoExit", "-Command", &use_it]);
        let typed = String::from_utf8(output.stdout).unwrap();
        let typed: Vec<_> = typed.lines().map(String::from).collect();
        (typed, String::from_utf8(output.stderr).unwrap())
    };
    let mut expected = [
        "init",
        "user",
        "starship init powershell --print-full-init",
        "mise activate pwsh",
        "zoxide init powershell --cmd j",
        "drive",
        "‘1’ 'q'",
        "mine",
        "here",
        "one",
        "two",
        "here",
        "the alias hostname is 'hostname /?', which needs a program named hostname, and none is on Path",
        "True",
    ];
    let (typed, errors) = run();
    assert_eq!(typed, expected);
    assert_eq!(errors, "");

    let script = pwsh_output(
        &fakes,
        &[
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            &format!(". '{profile}'; $global:order; late; [bool](Get-Alias g -ErrorAction Ignore)"),
        ],
    );
    let typed = String::from_utf8(script.stdout).unwrap();
    assert_eq!(typed.lines().collect::<Vec<_>>(), ["init", "here", "False"]);
    assert_eq!(String::from_utf8_lossy(&script.stderr), "");

    std::fs::write(&file, text.replace("MISTAKE", "}\n\" (")).unwrap();
    expected[expected.len() - 1] = "False";
    let (typed, errors) = run();
    assert_eq!(typed, expected, "{errors}");
    assert_ne!(errors, "");
}

/// What `code` prints in a session whose profile has `settings`, and which has only Windows' own
/// programs. The profile and `code` may print no error.
fn session(settings: &str, code: &str) -> String {
    let (dir, flake) = flake_with(&format!(
        "{{ home.stateVersion = \"26.11\"; programs.powershell.enable = true; {settings} }}"
    ));
    let plan = plan_of(&flake);
    let text = value_of(&plan, "path", PROFILE)["text"].as_str().unwrap();
    let profile = dir.path().join("profile.ps1");
    std::fs::write(&profile, text).unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let typed = format!(
        "Set-Location '{}'; . '{}'; {code}; exit",
        work.display(),
        profile.display()
    );
    let path = Path::new(r"C:\Windows\System32");
    let output = pwsh_output(path, &["-NoExit", "-Command", &typed]);
    assert_eq!(String::from_utf8_lossy(&output.stderr), "", "{text}");
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

#[test]
#[ignore = "needs the network, nixpkgs and PowerShell 7"]
fn any_name_makes_an_alias_or_function() {
    let settings = r#"
        programs.powershell = {
          functions = {
            "\\" = "'root'";
            "two\nlines" = "'function'";
            "?" = "'question'";
          };
          shellAliases = {
            "." = "Write-Output here";
            ".." = "Write-Output up";
            "..." = "Write-Output";
            "a\nb" = "Write-Output alias";
          };
        };
    "#;
    let code = "& '.'; .. 1; ... far; \\; & \"two`nlines\"; & \"a`nb\"; ?";
    assert_eq!(
        session(settings, code),
        "here\nup\n1\nfar\nroot\nfunction\nalias\nquestion\n"
    );
}

#[test]
#[ignore = "needs the network, nixpkgs and PowerShell 7"]
fn hooks_load_whatever_the_users_code_does() {
    let (dir, flake) = flake_with(
        r#"
        {
          home.stateVersion = "26.11";
          programs = {
            powershell = {
              enable = true;
              shellInit = "SHELL_INIT";
              interactiveShellInit = "INTERACTIVE";
            };
            starship.enable = true;
            mise.enable = true;
            zoxide.enable = true;
          };
        }
        "#,
    );
    let plan = plan_of(&flake);
    let text = value_of(&plan, "path", PROFILE)["text"].as_str().unwrap();
    let fakes = fake_programs(dir.path());
    let profile = dir.path().join("profile.ps1");
    let ends = r#"$global:order += "before"; "#;
    for (code, before, error) in [
        ("return", true, ""),
        ("throw \"mine\"", true, "mine"),
        ("break", true, ""),
        (
            "$ErrorActionPreference = \"Stop\"; Get-Item nowhere",
            true,
            "nowhere",
        ),
        ("if (", false, "Missing condition"),
    ] {
        for place in ["SHELL_INIT", "INTERACTIVE"] {
            let code = format!("{ends}{code}; $global:order += \"after\"");
            let text = text.replace(place, &code);
            let text = text.replace("SHELL_INIT", "").replace("INTERACTIVE", "");
            std::fs::write(&profile, text).unwrap();
            let typed = format!("$order = @(); . '{}'; $order; exit", profile.display());
            let output = pwsh_output(&fakes, &["-NoExit", "-Command", &typed]);
            let order = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
            let errors = String::from_utf8_lossy(&output.stderr);
            let expected = format!(
                "{}starship init powershell --print-full-init\nmise activate pwsh\nzoxide init powershell\n",
                if before { "before\n" } else { "" }
            );
            assert_eq!(order, expected, "{place} {code}: {errors}");
            assert!(errors.contains(error), "{error} in {errors}");
            assert_eq!(errors.is_empty(), error.is_empty(), "{errors}");
        }
    }

    let code = "nowhere; $global:order = @(\"went on\")";
    let text = text.replace("INTERACTIVE", code).replace("SHELL_INIT", "");
    std::fs::write(&profile, text).unwrap();
    let typed = format!(". '{}'; $order[0]; exit", profile.display());
    assert_eq!(pwsh(&fakes, &["-NoExit", "-Command", &typed]), "went on\n");
}

#[test]
#[ignore = "needs the network, nixpkgs and PowerShell 7"]
fn an_alias_can_have_the_name_of_what_it_runs() {
    let settings = r#"
        home.shellAliases = {
          ls = "ls -Force";
          cp = "cp -Recurse";
          mkdir = "mkdir -p";
          rm = "rm";
          cat = "cat -totalcount 1 -ErrorAction:Stop";
          sort = "sort -Descending -- | where.exe --x";
          pwd = "pwd -PSProvider FileSystem";
          gl = "gl -P";
          gtz = "gtz -Id";
          help = "help -Name";
          man = "man -Full";
          "cd.." = "cd..; Write-Output up";
          foreach = "foreach -Parallel";
          each = "foreach";
          where = "where { $_ -gt 1 }";
        };
    "#;
    let code = "[void](mkdir a/b); (Get-Item a/b).Attributes = 'Directory, Hidden'; \
                cp a c; (ls a).Name; Test-Path c/b; rm -Recurse -Force c; Test-Path c; \
                (mkdir a/b).Name; Set-Content two 'x', 'y'; cat two; \
                Set-Content cat.cmd, cp.cmd, ls.cmd, mkdir.cmd '@echo program %*'; $env:Path = \"$PWD;$env:Path\"; \
                cat two; cp two three; Test-Path three; (ls a).Name; mkdir e; Test-Path e";
    assert_eq!(
        session(settings, code),
        "b\nTrue\nFalse\nb\nx\nx\nTrue\nb\nprogram -p e\nFalse\n"
    );
    let code = "(mkdir f/g 'h i').Name; (mkdir j, k).Name; \
                (pwd).Path -eq $PWD.Path; try { gl } catch { \"$_\" }; \
                (gtz UTC).Id; \
                function show { 'paged' }; $env:PAGER = 'show'; help Get-Item; man Get-Item; cd..; cd work; \
                1, 2 | foreach { $_ * 2 } | Sort-Object; 3 | each { $_ }; 1, 2 | where; \
                Set-Content mkdir.cmd '@echo program %*'; $env:Path = \"$PWD;$env:Path\"; mkdir e; \
                . (Join-Path $PWD ../profile.ps1); (ls f).Name";
    assert_eq!(
        session(settings, code),
        "g\nh i\nj\nk\nTrue\nthe alias gl is 'gl -P', which needs a program named gl, and none is on Path\nUTC\npaged\npaged\nup\n2\n4\n3\n2\nprogram -p e\ng\n"
    );
}

#[test]
#[ignore = "needs the network, nixpkgs and PowerShell 7"]
fn options_of_another_program_never_reach_powershells_command() {
    let settings = r#"
        home.shellAliases = {
          cp = "cp -i";
          ls = "ls --color=auto";
          rm = "rm -iv";
          kill = "kill -9";
          cat = "cat -Tot 1";
          mv = "mv -Force -i";
          grep = "grep --color=auto";
        };
    "#;
    let code = "Set-Content one x; \
                foreach ($try in { cp one two }, { ls }, { rm one }, { kill nobody }, { cat one }, { mv one two }, { 'x' | grep x }) \
                { try { & $try; 'ran' } catch { \"$_\" } }; (Get-ChildItem).Name; \
                Set-Content cp.cmd, ls.cmd, rm.cmd, kill.cmd, cat.cmd, mv.cmd, grep.cmd '@echo %~n0 %*'; $env:Path = \"$PWD;$env:Path\"; \
                cp one two; ls; rm one; kill nobody; cat one; mv one two; 'x' | grep x";
    let missing: String = [
        ("cp", "cp -i"),
        ("ls", "ls --color=auto"),
        ("rm", "rm -iv"),
        ("kill", "kill -9"),
        ("cat", "cat -Tot 1"),
        ("mv", "mv -Force -i"),
        ("grep", "grep --color=auto"),
    ]
    .map(|(name, command)| {
        format!("the alias {name} is '{command}', which needs a program named {name}, and none is on Path\n")
    })
    .concat();
    assert_eq!(
        session(settings, code),
        missing
            + "one\ncp -i one two\nls --color=auto\nrm -iv one\nkill -9 nobody\n\
               cat -Tot 1 one\nmv -Force -i one two\ngrep --color=auto x\n"
    );
}

#[test]
#[ignore = "needs the network, nixpkgs and PowerShell 7"]
fn an_alias_with_arguments_passes_on_its_input() {
    let settings = r#"
        home.shellAliases = {
          fs = "findstr /i";
          findstr = "findstr /i";
          sort = "sort -Unique";
          up = "Sort-Object -Descending; Write-Output then";
          both = "findstr /i x && Write-Output";
          sorted = "sort.exe /r";
        };
    "#;
    let code = "'Abc', 'xyz' | fs abc; 'Abc', 'xyz' | findstr abc; 'b', 'a', 'b' | sort; 1, 2 | up; 'X' | both yes; \
                Set-Content file 'Abc', 'xyz'; fs abc file; sorted file; sort -InputObject 5; @() | sorted; 'end'";
    assert_eq!(
        session(settings, code),
        "Abc\nAbc\na\nb\n2\n1\nthen\nX\nyes\nAbc\nxyz\nAbc\n5\nend\n"
    );
}

/// Each producer never ends, so the test ends only when its alias is started before the input does.
#[test]
#[ignore = "needs the network, nixpkgs and PowerShell 7"]
fn an_alias_gets_its_input_as_it_arrives() {
    let settings = r#"
        home.shellAliases = {
          match = "Select-String -SimpleMatch first";
          sls = "sls -SimpleMatch first";
          stopped = "cmd.exe /c exit 7";
          reply = "ping -n 2";
          wrong = "Select-String -Nope";
          each = "foreach -Process";
          quiet = "cmd.exe /c more 2>$null";
          text = "Select-String -NotMatch -SimpleMatch 'a > b' -CaseSensitive";
          block = "ForEach-Object { '}'; ($_) > $null; $_ }";
          brackets = "Select-String -SimpleMatch (& { 'a' > $null; 'first' })";
        };
    "#;
    let code = "function lines { while ($true) { 'first'; Start-Sleep -Milliseconds 20 } }; \
                foreach ($name in 'match', 'sls', 'text', 'block', 'brackets') { \"$(lines | & $name | Select-Object -First 1)\" }; \
                (reply 127.0.0.1 | Select-Object -First 3).Count; \
                stopped; \"$? $LASTEXITCODE\"; 'x' | stopped; \"$? $LASTEXITCODE\"; \
                stopped && 'no'; $Error.Clear(); wrong 2>$null; $Error.Count; 'q' | quiet | Select-Object -First 1; 3 | each { $_ }; 'end'";
    assert_eq!(
        session(settings, code),
        "first\nfirst\nfirst\n}\nfirst\n3\nFalse 7\nFalse 7\n1\nq\n3\nend\n"
    );
}

/// Each value run through its alias has to do what it does when it is typed out.
/// Only the start of an error may differ, where PowerShell names the function and the line.
#[test]
#[ignore = "needs the network, nixpkgs and PowerShell 7"]
fn an_alias_redirects_as_its_value_does() {
    let values = [
        ("out", "Write-Output a > log"),
        ("append", "Write-Output a >> log"),
        ("close", "Write-Output a>log"),
        ("early", "Write-Output > log a"),
        ("err", "Write-Error e 2> log"),
        ("errappend", "Write-Error e 2>> log"),
        (
            "every",
            "& { Write-Output a; Write-Warning w; Write-Error e } *> log",
        ),
        (
            "everyappend",
            "& { Write-Output a; Write-Warning w } *>> log",
        ),
        ("merge", "Write-Error e 2>&1"),
        ("mergeall", "& { Write-Output a; Write-Warning w } *>&1"),
        ("warning", "Write-Warning w 3> log"),
        ("verbose", "Write-Verbose v -Verbose 4> log"),
        ("debug", "Write-Debug d -Debug 5> log"),
        ("information", "Write-Information i 6> log"),
        ("host", "Write-Host h 6>&1"),
        (
            "several",
            "& { Write-Output a; Write-Error e; Write-Warning w } > log 2> err 3>&1",
        ),
        (
            "mergefile",
            "& { Write-Output a; Write-Error e } 2>&1 > log",
        ),
        ("nothing", "Write-Output a > $null"),
        ("spaces", "Write-Output a > \"a log\""),
        ("variable", "Write-Output a > $target"),
        ("braced", "Write-Output a > ${target}"),
        ("computed", "Write-Output a > (Join-Path . \"b log\")"),
        ("intext", "Write-Output \"a > log\" '2>&1'"),
        ("escaped", "Write-Output a`>log"),
        ("escapedquote", "Write-Output it`'s > 'log'"),
        ("quoteintext", "Write-Output \"a`\"b\" > \"log\""),
        ("inblock", "ForEach-Object { \"<$_>\" > log; $_ }"),
        (
            "innested",
            "& { & { Write-Output a > log }; Write-Output b }",
        ),
        ("bracetext", "& { '}' } > 'log'"),
        ("inparens", "Write-Output (& { Write-Output a > log; 'b' })"),
        (
            "insub",
            "Write-Output $(Write-Error e 2>&1) $(Write-Output a > log)",
        ),
        ("insubtext", "Write-Output \"$(Write-Output a > log)b\""),
        ("piped", "Select-String -SimpleMatch a > log"),
        (
            "middle",
            "ForEach-Object { $_; Write-Error e } 2> log | Sort-Object",
        ),
        ("middleall", "Write-Output b a > log | Sort-Object"),
        (
            "middlemerge",
            "Write-Error e 2>&1 | ForEach-Object { \"got $_\" }",
        ),
        ("last", "Sort-Object | Select-Object -First 1 > log"),
        ("option", "Write-Output > log -InputObject"),
        ("two", "Write-Output a > log; Write-Output b"),
        ("native", "cmd.exe /c echo native > log"),
        (
            "nativeerr",
            "cmd.exe /c 'echo out& echo err>&2& exit 3' 2> log",
        ),
        ("nativemerge", "cmd.exe /c 'echo err>&2& exit 3' 2>&1"),
        ("nativeall", "cmd.exe /c 'echo err>&2& exit 3' *> log"),
        ("nativeinput", "findstr.exe /n a > log"),
        (
            "nativemiddle",
            "findstr.exe /n a 2>&1 | Sort-Object -Descending > log",
        ),
        ("ls", "ls -Name > own"),
        ("gci", "gci 2>&1 -Name"),
        ("sort", "sort > own"),
        ("echo", "echo a > log"),
        ("cmd", "cmd /c echo native > log"),
    ];
    let aliases: String = values
        .map(|(name, value)| format!("{name} = {};\n", format!("{value:?}").replace("${", "\\${")))
        .concat();
    let report = |settings: &str, typed: fn(&(&str, &str)) -> String| {
        let lines = values
            .each_ref()
            .map(|value| format!("'{}'", typed(value).replace('\'', "''")));
        let code = format!(
            "$target = 'c log'; $start = '(?m)^[\\w-]+: (\\r\\nLine \\|\\r\\n.*\\r\\n.*\\r\\n +\\| )?'; \
             foreach ($line in {}) {{ foreach ($before in '', \"'b', 'a' | \") {{ foreach ($after in '', ' z') {{ \
             Push-Location (New-Item -ItemType Directory (New-Guid)); Set-Content log old; $global:LASTEXITCODE = 0; \
             $said = @(try {{ . ([scriptblock]::Create($before + $line + $after)) 2> ../2 3> ../3 4> ../4 5> ../5 6> ../6 | ForEach-Object {{ \"$($_.GetType().Name) $_\" }} }} catch {{ \"threw $_\" }}); \
             $files = @(Get-Item ../?, * | ForEach-Object {{ \"$($_.Name): $((Get-Content -Raw $_) -replace $start, 'error: ')\" }}); \
             ConvertTo-Json -Compress @(\"$before$after\", \"$LASTEXITCODE\", $said, $files).ForEach({{ $_ }}).Replace(\"$PWD\", ''); Pop-Location }} }} }}",
            lines.join(", ")
        );
        session(settings, &code)
    };
    let direct = report("", |(_, value)| value.to_string());
    let through = report(
        &format!("home.shellAliases = {{ {aliases} }};"),
        |(name, _)| name.to_string(),
    );
    assert_eq!(direct.lines().count(), values.len() * 4, "{direct}");
    assert_eq!(through.lines().count(), values.len() * 4, "{through}");
    let wrong: Vec<_> = direct
        .lines()
        .zip(through.lines())
        .enumerate()
        .filter(|(_, (direct, through))| direct != through)
        .map(|(at, (direct, through))| {
            let (name, value) = values[at / 4];
            format!("{name} = {value}\n  direct {direct}\n  alias  {through}\n")
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} differ:\n{}",
        wrong.len(),
        wrong.concat()
    );
}

#[test]
#[ignore = "needs the network, nixpkgs and PowerShell 7"]
fn an_alias_can_be_a_statement() {
    let settings = r#"
        programs.powershell.shellAliases = {
          q = "exit";
          seven = "if ($true) { 7 }";
          exiftool = "exit-tool";
        };
    "#;
    let code = "seven; (Get-Alias exiftool).Definition; q; 'still here'";
    assert_eq!(session(settings, code), "7\nexit-tool\n");
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn shell_hooks_are_turned_off_as_in_home_manager() {
    let profile = |settings: &str| {
        let (_dir, flake) = flake_with(&format!(
            r#"
            {{
              home.stateVersion = "26.11";
              programs = {{
                powershell.enable = true;
                powershell.shellInit = "$a = 1";
                starship.enable = true;
                mise.enable = true;
                zoxide.enable = true;
              }};
              xdg.userDirs.documents = "D:/Papers";
              {settings}
            }}
            "#
        ));
        let output = win_rebuild("build", &flake);
        let text = plan_at(&succeeded(&output));
        let path = "D:/Papers/PowerShell/Microsoft.PowerShell_profile.ps1";
        value_of(&text, "path", path)["text"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let text = profile("home.shell.enableShellIntegration = false;");
    assert!(
        text.contains(" switch.\ndo { try { . ([scriptblock]::Create('$a = 1\n"),
        "{text}"
    );
    let text = profile(
        "home.shell.enablePowerShellIntegration = false; programs.zoxide.enablePowerShellIntegration = true;",
    );
    assert!(text.contains("zoxide init") && !text.contains("starship") && !text.contains("mise"));
    let text = profile("programs.mise.package = null;");
    assert!(
        text.contains("starship init") && !text.contains("mise"),
        "{text}"
    );
}

const PROGRAMS: &str = r#"
    programs.gh = {
      enable = true;
      settings = { git_protocol = "ssh"; aliases.co = "pr checkout"; };
    };
    programs.ghostty = { enable = true; settings.font-size = 12; themes.dusk.background = "111111"; };
    programs.vscode = {
      enable = true;
      profiles.default = {
        userSettings."editor.tabSize" = 2;
        keybindings = [ { key = "ctrl+k"; command = "x"; } ];
        extensions = [ pkgs.vscode-extensions.bbenoist.nix pkgs.vscode-extensions.ms-python.python ]
          ++ pkgs.vscode-utils.extensionsFromVscodeMarketplace [
            { name = "go"; publisher = "golang"; version = "0.46.1"; sha256 = ""; }
          ];
      };
    };
"#;

#[test]
#[ignore = "needs the network and nixpkgs"]
fn files_land_where_windows_programs_read_them() {
    let (_dir, flake) = flake_with(&format!(
        r#"
        {{ pkgs, ... }}:
        {{
          home.stateVersion = "26.11";
          {PROGRAMS}
          programs.vscode.argvSettings.a = 1;
          home.shellAliases.x = "y";
          home.file.".vscode/extensions/own/a".text = "own";
          xdg.configFile = {{
            "known/a/b".text = "b";
            "known/a.txt".text = "a";
            "full/a".text = "a";
            "stays/a".text = "a";
            "new/a".text = "a";
          }};
          windows.fileLocations = {{
            ".config/known" = "AppData/Local/Known";
            ".config/known/a.txt" = "a.ini";
            ".config/full" = "D:/full";
            ".config/stays" = null;
            ".config/ghostty/themes" = "themes";
          }};
        }}
        "#
    ));
    let output = win_rebuild("build", &flake);
    let said = String::from_utf8_lossy(&output.stderr).into_owned();
    let plan = plan_at(&succeeded(&output));
    let text = |path: &str| {
        let value = value_of(&plan, "path", path);
        value["text"].as_str().unwrap().to_string()
    };
    assert_eq!(
        text("AppData/Roaming/GitHub CLI/config.yml"),
        "\"aliases\":\n  \"co\": \"pr checkout\"\n\"git_protocol\": \"ssh\"\n\"version\": \"1\"\n"
    );
    assert_eq!(
        text("AppData/Local/ghostty/config.ghostty"),
        "font-size = 12\n"
    );
    assert_eq!(text("themes/dusk"), "background = 111111\n");
    let code = "scoop/persist/vscode/data";
    let settings = "{\n  \"editor.tabSize\": 2\n}\n";
    assert_eq!(
        text(&format!("{code}/user-data/User/settings.json")),
        settings
    );
    assert!(text(&format!("{code}/user-data/User/keybindings.json")).contains("ctrl+k"));
    assert_eq!(text(&format!("{code}/argv.json")), "{\n  \"a\": 1\n}\n");
    for path in [
        "AppData/Local/Known/a/b",
        "a.ini",
        "D:/full/a",
        ".config/stays/a",
        ".config/new/a",
    ] {
        text(path);
    }
    assert!(
        said.contains("set windows.fileLocations.\".config/new\""),
        "{said}"
    );
    assert_eq!(
        said.matches("nix-win doesn't know where").count(),
        1,
        "{said}"
    );
    assert!(said.contains("home.shellAliases does nothing"), "{said}");

    let python = value_of(&plan, "id", "ms-python.python");
    assert_eq!(python["editor"], "vscode");
    assert_eq!(python["profile"], "default");
    assert!(python["version"].is_string());
    assert_eq!(value_of(&plan, "id", "golang.go")["version"], "0.46.1");
    assert!(
        said.contains("install the vscode extension bbenoist.Nix"),
        "{said}"
    );
    assert_eq!(text(".vscode/extensions/own/a"), "own");
    assert!(
        !plan.to_string().contains("extensions-immutable"),
        "{plan:#}"
    );
    assert!(!plan.to_string().contains("extensions/golang"), "{plan:#}");
    let changes = succeeded(&win_rebuild("dry-activate", &flake));
    for part in ["GitHub CLI", "config.ghostty", "extension golang.go 0.46.1"] {
        assert!(changes.contains(part), "{part} in {changes}");
    }
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn files_stay_for_programs_that_follow_xdg() {
    let (_dir, flake) = flake_with(&format!(
        r#"
        {{ pkgs, ... }}:
        {{
          home.stateVersion = "26.11";
          xdg.enable = true;
          {PROGRAMS}
          programs.bat = {{ enable = true; config.theme = "x"; }};
          programs.ghostty.installBatSyntax = false;
          programs.vscode.package = null;
          programs.vscode.profiles.work = {{
            userSettings.b = 1;
            extensions = [ pkgs.vscode-extensions.bbenoist.nix ];
          }};
        }}
        "#
    ));
    let plan = plan_of(&flake);
    for path in [
        ".config/gh/config.yml",
        ".config/ghostty/config",
        "AppData/Roaming/bat/config",
        "AppData/Roaming/Code/User/settings.json",
        "AppData/Roaming/Code/User/profiles/work/settings.json",
    ] {
        value_of(&plan, "path", path);
    }
    value_of(&plan, "profile", "work");
    assert!(!plan.to_string().contains("extensions.json"), "{plan:#}");
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn the_xdg_variable_and_the_files_agree() {
    let config = |settings: &str| {
        flake_with(&format!(
            "{{ lib, ... }}: {{ home.stateVersion = \"26.11\"; {settings} \
             programs.gh = {{ enable = true; settings.git_protocol = \"ssh\"; }}; }}"
        ))
    };
    for settings in [
        r#"home.sessionVariables.XDG_CONFIG_HOME = "D:/settings";"#,
        r#"home.sessionVariables.XDG_CONFIG_HOME = "$HOME/.config"; xdg.configHome = "D:/settings";"#,
    ] {
        let (_dir, flake) = config(settings);
        let text = refused(&flake);
        for name in ["home.sessionVariables.XDG_CONFIG_HOME is", "xdg.configHome"] {
            assert!(text.contains(name), "{name} in {text}");
        }
    }
    for (settings, path) in [
        (
            r#"home.sessionVariables.XDG_CONFIG_HOME = "$HOME\\.config\\";"#,
            ".config/gh/config.yml",
        ),
        (
            r#"xdg.enable = true; xdg.configHome = "D:/settings";"#,
            "D:/settings/gh/config.yml",
        ),
        (
            "xdg.enable = true; home.sessionVariables.XDG_CONFIG_HOME = lib.mkForce null;",
            "AppData/Roaming/GitHub CLI/config.yml",
        ),
    ] {
        let (_dir, flake) = config(settings);
        value_of(&plan_of(&flake), "path", path);
    }
}

#[test]
#[ignore = "needs the network and nixpkgs"]
fn an_error_in_a_program_names_it() {
    for (program, name) in [
        (
            "programs.helix = { enable = true; settings.theme = \"x\"; };",
            "helix/config.toml",
        ),
        (
            "programs.lesspipe.enable = true;",
            "home.sessionVariables.LESSOPEN",
        ),
        (
            "programs.neovim = { enable = true; plugins = [ pkgs.vimPlugins.vim-nix ]; };",
            "nvim/site/pack",
        ),
    ] {
        let (_dir, flake) = flake_with(&format!(
            "{{ pkgs, ... }}: {{ home.stateVersion = \"26.11\"; {program} }}"
        ));
        let text = refused(&flake);
        assert!(text.contains(name), "{name} in {text}");
    }
}

/// A flake without nixpkgs, whose plan has `note` as its one note. `lock` has the nodes.
fn small_flake(inputs: &str, note: &str, lock: Value) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let flake = format!(
        r#"{{
          inputs = {{ {inputs} }};
          outputs = inputs: {{
            windowsConfigurations.pc.config.system.build.plan = {{
              version = 1;
              user = null;
              entries = [ ];
              notes = [ ({note}) ];
              errors = [ ];
            }};
          }};
        }}"#
    );
    std::fs::write(dir.path().join("flake.nix"), flake).unwrap();
    let lock = json!({ "version": 7, "root": "root", "nodes": lock });
    std::fs::write(dir.path().join("flake.lock"), lock.to_string()).unwrap();
    let flake = format!("{}#pc", dir.path().display());
    (dir, flake)
}

fn refused(flake: &str) -> String {
    let output = win_rebuild("build", flake);
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(
        !output.status.success() && output.stdout.is_empty(),
        "{text}"
    );
    text
}

#[test]
#[ignore = "needs the network"]
fn a_relative_input_is_checked_against_its_hash() {
    let lock = |hash: Option<String>| {
        let mut locked = json!({ "type": "path", "path": "./raw" });
        if let Some(hash) = hash {
            locked["narHash"] = hash.into();
        }
        json!({
            "root": { "inputs": { "raw": "raw" } },
            "raw": {
                "flake": false, "parent": [], "locked": locked,
                "original": { "type": "path", "path": "./raw" },
            },
        })
    };
    let tree = Node::Dir(Dir::from([(
        b"value".to_vec(),
        Node::File {
            executable: false,
            contents: b"now".to_vec(),
        },
    )]));
    let build = |hash| {
        let input = r#"raw = { url = "./raw"; flake = false; };"#;
        let note = r#"builtins.readFile (inputs.raw + "/value")"#;
        let (dir, flake) = small_flake(input, note, lock(hash));
        std::fs::create_dir(dir.path().join("raw")).unwrap();
        std::fs::write(dir.path().join("raw/value"), "now").unwrap();
        (dir, flake)
    };
    for hash in [None, Some(nar_hash(&tree))] {
        let (_dir, flake) = build(hash);
        assert_eq!(plan_of(&flake)["notes"], json!(["now"]));
    }
    let (_dir, flake) = build(Some(nar_hash(&Node::Dir(Dir::new()))));
    let text = refused(&flake);
    assert!(
        text.contains("the input 'raw'") && text.contains("stale"),
        "{text}"
    );
}

#[test]
#[ignore = "needs the network"]
fn a_follows_that_no_flake_declares_is_stale() {
    let relative = |path: &str, parent: Value, inputs: Value| {
        let source = json!({ "type": "path", "path": path });
        json!({ "locked": source, "original": source, "parent": parent, "inputs": inputs })
    };
    let build = |declared: &str, inner: &str, target: Value| {
        let lock = json!({
            "root": { "inputs": { "p": "p", "choice": "choice" } },
            "choice": relative("./choice", json!([]), json!({})),
            "p": relative("./p", json!([]), json!({ "c": "c", "d": "d" })),
            "c": relative("./c", json!(["p"]), json!({})),
            "d": relative("./d", json!(["p"]), json!({ "x": target })),
        });
        let inputs =
            format!(r#"choice.url = "path:./choice"; p = {{ url = "path:./p"; {declared} }};"#);
        let (dir, flake) = small_flake(&inputs, "inputs.p.value", lock);
        let write = |path: &str, text: &str| {
            let folder = dir.path().join(path);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("flake.nix"), text).unwrap();
        };
        let value = |value: &str| format!("{{ outputs = _: {{ value = \"{value}\"; }}; }}");
        write("choice", &value("choice"));
        write("p/c", &value("c"));
        write(
            "p/d",
            r#"{ inputs.x.url = "path:../c"; outputs = { x, ... }: { inherit (x) value; }; }"#,
        );
        write(
            "p",
            &format!(
                r#"{{
                  inputs = {{ c.url = "path:./c"; d = {{ url = "path:./d"; {inner} }}; }};
                  outputs = {{ d, ... }}: {{ inherit (d) value; }};
                }}"#
            ),
        );
        (dir, flake)
    };
    let from_root = r#"inputs.d.inputs.x.follows = "choice";"#;
    let from_p = r#"inputs.x.follows = "c";"#;
    let (_dir, flake) = build(from_root, "", json!(["choice"]));
    assert_eq!(plan_of(&flake)["notes"], json!(["choice"]));
    let (_dir, flake) = build("", from_p, json!(["p", "c"]));
    assert_eq!(plan_of(&flake)["notes"], json!(["c"]));

    let (_dir, flake) = build("", "", json!(["choice"]));
    let text = refused(&flake);
    assert!(text.contains("'p/d/x' follow 'choice'"), "{text}");
    let (_dir, flake) = build("", "", json!(["p", "c"]));
    let text = refused(&flake);
    assert!(text.contains("'p/d/x' follow 'p/c'"), "{text}");
}

#[test]
#[ignore = "needs the network"]
fn both_forms_of_an_input_match_the_lock() {
    let git = json!({ "type": "git", "url": "file:///C:/no/such" });
    let sub = json!({ "type": "gitlab", "owner": "a%2Fb", "repo": "r" });
    let lock = json!({
        "root": { "inputs": { "set": "set", "url": "url", "sub": "sub" } },
        "set": { "original": git, "locked": git },
        "url": { "original": git, "locked": git },
        "sub": { "original": sub, "locked": sub },
    });
    let inputs = r#"
        set = { type = "git"; url = "file:///C:/no/such"; };
        url.url = "git+file:///C:/no/such";
        sub.url = "gitlab:a%2Fb/r";
    "#;
    let (_dir, flake) = small_flake(inputs, r#""unused""#, lock);
    assert_eq!(plan_of(&flake)["notes"], json!(["unused"]));
}
