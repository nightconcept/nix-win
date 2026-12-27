{ config, lib, ... }:
let
  inherit (lib) mkOption types;
  cfg = config.system.defaults;

  absent = {
    type = "absent";
  };

  value = key: name: on: off: {
    inherit
      key
      name
      on
      off
      ;
  };
  advanced = value "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";
  content = value "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\ContentDeliveryManager";
  policy = path: value "HKLM\\SOFTWARE\\Policies\\Microsoft\\${path}";
  version = path: value "HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\${path}";
  input = path: value "HKCU\\Software\\Microsoft\\InputPersonalization${path}";
  siuf = value "HKCU\\Software\\Microsoft\\Siuf\\Rules";

  # Each option is true, false, or null for leaving it alone. `on` is what Windows has by default
  # where the option turns something of Windows off.
  switches = {
    explorer = {
      showFileExtensions = {
        description = "Whether File Explorer shows file name extensions.";
        values = [ (advanced "HideFileExt" 0 1) ];
      };
      showCopilotButton = {
        description = "Whether the taskbar has the Copilot button.";
        values = [ (advanced "ShowCopilotButton" 1 0) ];
      };
      classicContextMenu = {
        description = "Whether a right click shows the whole menu at once, as before Windows 11.";
        values = [
          (value "HKCU\\Software\\Classes\\CLSID\\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}\\InprocServer32" ""
            ""
            absent
          )
        ];
      };
    };
    start = {
      trackPrograms = {
        description = "Whether Windows notes which programs you start, for Start and search.";
        values = [ (advanced "Start_TrackProgs" 1 0) ];
      };
      showRecommendations = {
        description = "Whether Start recommends tips, shortcuts and new apps.";
        values = [ (advanced "Start_IrisRecommendations" 1 0) ];
      };
      showAccountNotifications = {
        description = "Whether Start shows notices about your Microsoft account.";
        values = [ (advanced "Start_AccountNotifications" 1 0) ];
      };
      showHibernate = {
        description = "Whether the power menu has Hibernate.";
        values = [ (version "Explorer\\FlyoutMenuSettings" "ShowHibernateOption" 1 0) ];
      };
    };
    search = {
      bing = {
        description = "Whether the search of Start asks Bing.";
        values = [
          (value "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Search" "BingSearchEnabled" 1 0)
        ];
      };
      suggestions = {
        description = "Whether the search box suggests things from the web.";
        values = [ (policy "Windows\\Explorer" "DisableSearchBoxSuggestions" absent 1) ];
      };
    };
    ads = {
      suggestions = {
        description = "Whether Windows suggests apps and content in Start, Settings and notifications.";
        values = [
          (content "SystemPaneSuggestionsEnabled" 1 0)
          (content "SubscribedContent-338388Enabled" 1 0)
          (content "SubscribedContent-338389Enabled" 1 0)
          (content "SoftLandingEnabled" 1 0)
        ];
      };
      installSuggestedApps = {
        description = "Whether Windows installs apps that you didn't ask for.";
        values = [
          (content "SilentInstalledAppsEnabled" 1 0)
          (policy "Windows\\CloudContent" "DisableWindowsConsumerFeatures" absent 1)
        ];
      };
    };
    privacy = {
      advertisingId = {
        description = "Whether apps may use your advertising ID.";
        values = [
          (value "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\AdvertisingInfo" "Enabled" 1 0)
        ];
      };
      tailoredExperiences = {
        description = "Whether Microsoft uses diagnostic data for tips and ads.";
        values = [
          (value "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Privacy"
            "TailoredExperiencesWithDiagnosticDataEnabled"
            1
            0
          )
        ];
      };
      onlineSpeech = {
        description = "Whether speech is sent to Microsoft to recognize it.";
        values = [
          (value "HKCU\\Software\\Microsoft\\Speech_OneCore\\Settings\\OnlineSpeechPrivacy" "HasAccepted" 1 0)
        ];
      };
      inkingAndTyping = {
        description = "Whether Windows learns from what you type and write.";
        values = [
          (value "HKCU\\Software\\Microsoft\\Input\\TIPC" "Enabled" 1 0)
          (input "" "RestrictImplicitInkCollection" 0 1)
          (input "" "RestrictImplicitTextCollection" 0 1)
          (input "\\TrainedDataStore" "HarvestContacts" 1 0)
          (value "HKCU\\Software\\Microsoft\\Personalization\\Settings" "AcceptedPrivacyPolicy" 1 0)
        ];
      };
      telemetry = {
        description = "Whether Windows sends more than the required diagnostic data.";
        values = [ (version "Policies\\DataCollection" "AllowTelemetry" absent 0) ];
      };
      feedbackRequests = {
        description = "Whether Windows asks for feedback.";
        values = [
          (siuf "NumberOfSIUFInPeriod" absent 0)
          (siuf "PeriodInNanoSeconds" absent absent)
        ];
      };
      activityHistory = {
        description = "Whether Windows keeps and sends a history of what you did.";
        values = [
          (policy "Windows\\System" "PublishUserActivities" absent 0)
          (policy "Windows\\System" "UploadUserActivities" absent 0)
        ];
      };
      location = {
        description = "Whether apps may ask where this PC is.";
        values = [
          (version "CapabilityAccessManager\\ConsentStore\\location" "Value" "Allow" "Deny")
          (value
            "HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Sensor\\Overrides\\{BFA794E4-F964-4FDB-90F6-51056BFE4B44}"
            "SensorPermissionState"
            1
            0
          )
        ];
      };
      mapUpdates = {
        description = "Whether Windows updates its offline maps by itself.";
        values = [ (value "HKLM\\SYSTEM\\Maps" "AutoUpdateEnabled" 1 0) ];
      };
      copilot = {
        description = "Whether Windows Copilot can be used.";
        values = [ (policy "Windows\\WindowsCopilot" "TurnOffWindowsCopilot" absent 1) ];
      };
      recall = {
        description = "Whether Recall may be turned on, which keeps pictures of your screen.";
        values = [
          (policy "Windows\\WindowsAI" "DisableAIDataAnalysis" absent 1)
          (policy "Windows\\WindowsAI" "AllowRecallEnablement" absent 0)
        ];
      };
    };
    storageSense.enable = {
      description = "Whether Storage Sense deletes files by itself when a drive fills up.";
      values = [
        (value "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\StorageSense\\Parameters\\StoragePolicy"
          "01"
          1
          0
        )
      ];
    };
    gameBar.recording = {
      description = "Whether the Game Bar can record games.";
      values = [
        (value "HKCU\\System\\GameConfigStore" "GameDVR_Enabled" 1 0)
        (policy "Windows\\GameDVR" "AllowGameDVR" absent 0)
      ];
    };
    uac = {
      promptAdministrators = {
        description = ''
          Whether Windows asks before a program of an administrator gets administrator rights. When
          false, any program you start can take them, and win-rebuild's own step asks nothing either.
        '';
        values = [ (version "Policies\\System" "ConsentPromptBehaviorAdmin" 5 0) ];
      };
      dimDesktop = {
        description = "Whether that question is on a desktop of its own, where no program can answer it.";
        values = [ (version "Policies\\System" "PromptOnSecureDesktop" 1 0) ];
      };
    };
  };

  switchEntries = lib.flatten (
    lib.mapAttrsToList (
      group:
      lib.mapAttrsToList (
        optionName:
        { values, ... }:
        let
          wanted = cfg.${group}.${optionName};
        in
        lib.optionals (wanted != null) (
          map (
            { key, name, on, off }:
            lib.nixWin.entry {
              kind = "registry";
              option = [ "system" "defaults" group optionName ];
              value = {
                inherit key name;
                value = if wanted then on else off;
              };
            }
          ) values
        )
      )
    ) switches
  );

  raw = mkOption {
    type = types.attrsOf (types.attrsOf types.anything);
    default = { };
    example = {
      "Software\\Example" = {
        Number = 1;
        Text = "x";
        Gone.type = "absent";
        "" = "the default value of the key";
      };
    };
  };
  kinds = ''
    A number or a Boolean is a DWORD, a string an SZ (an EXPAND_SZ if it has a `%VARIABLE%`) and a list
    of strings a MULTI_SZ. For another type, or for a value that is to be gone, give `{ type; value; }` with the type `expandString`,
    `qword`, `binary` (in hex) or `absent` (without a value).
  '';

  valuesOf =
    option: hive: needsAdmin:
    lib.concatLists (
      lib.mapAttrsToList (
        key:
        lib.mapAttrsToList (
          name: value:
          lib.nixWin.entry {
            kind = "registry";
            option = [ "system" "defaults" option key name ];
            inherit needsAdmin;
            value = {
              key = "${hive}\\${key}";
              inherit name value;
            };
          }
        )
      ) cfg.${option}
    );
in
{
  options.system.defaults =
    lib.mapAttrs (
      _:
      lib.mapAttrs (
        _:
        { description, ... }:
        mkOption {
          type = types.nullOr types.bool;
          default = null;
          inherit description;
        }
      )
    ) switches
    // {
      CustomUserPreferences = raw // {
        description = "Registry values below HKEY_CURRENT_USER, by key and name.\n${kinds}";
      };
      CustomSystemPreferences = raw // {
        description = "Registry values below HKEY_LOCAL_MACHINE, by key and name.\n${kinds}";
      };
    };

  config.nix-win.plan.entries =
    switchEntries
    ++ valuesOf "CustomUserPreferences" "HKCU" false
    ++ valuesOf "CustomSystemPreferences" "HKLM" true;
}
