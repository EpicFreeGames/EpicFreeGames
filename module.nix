{
  epicfreegamesPkg,
  sitePkg,
}:
{
  config,
  lib,
  ...
}:

let
  cfg = config.services.epicfreegames;
  dataDir = "/var/lib/epicfreegames";
in
{
  options.services.epicfreegames = {
    enable = lib.mkEnableOption "EpicFreeGames";

    roles = lib.mkOption {
      type = lib.types.listOf (
        lib.types.enum [
          "web"
          "webhook-sender"
          "discord-handler"
        ]
      );
      default = [
        "web"
        "webhook-sender"
        "discord-handler"
      ];
      description = "Roles to run in this EpicFreeGames service";
    };

    migrate = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Run database migrations before starting the service";
    };

    environment = lib.mkOption {
      type = lib.types.attrsOf lib.types.str;
      default = { };
      description = "Environment variables to pass to EpicFreeGames";
    };

    environmentFile = lib.mkOption {
      type = lib.types.nullOr (lib.types.either lib.types.str (lib.types.listOf lib.types.str));
      default = null;
      description = "Runtime path or list of paths to environment files containing EpicFreeGames configuration and secrets";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = cfg.roles != [ ];
        message = "services.epicfreegames.roles must contain at least one role";
      }
    ];

    users.groups.epicfreegames = { };
    users.users.epicfreegames = {
      isSystemUser = true;
      group = "epicfreegames";
    };

    systemd.services.epicfreegames = {
      description = "EpicFreeGames";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [
        "network-online.target"
        "postgresql.service"
      ];
      environment = {
        SITE_DIR = "${sitePkg}";
      }
      // cfg.environment;

      serviceConfig = {
        ExecStartPre = lib.mkIf cfg.migrate "${epicfreegamesPkg}/bin/epicfreegames migrate";
        ExecStart = "${epicfreegamesPkg}/bin/epicfreegames run --roles ${lib.concatStringsSep "," cfg.roles}";
        Restart = "always";
        RestartSec = 5;
        TimeoutStopSec = 45;
        User = "epicfreegames";
        Group = "epicfreegames";

        StateDirectory = "epicfreegames";
        StateDirectoryMode = "0700";
        WorkingDirectory = dataDir;

        EnvironmentFile = lib.mkIf (cfg.environmentFile != null) (lib.toList cfg.environmentFile);

        CapabilityBoundingSet = [ "" ];
        DeviceAllow = [ "" ];
        LimitCORE = 0;
        LockPersonality = true;
        MemoryDenyWriteExecute = true;
        NoNewPrivileges = true;
        PrivateDevices = true;
        PrivateMounts = true;
        PrivateTmp = true;
        PrivateUsers = true;
        ProcSubset = "pid";
        ProtectClock = true;
        ProtectControlGroups = true;
        ProtectHome = true;
        ProtectHostname = true;
        ProtectKernelLogs = true;
        ProtectKernelModules = true;
        ProtectKernelTunables = true;
        ProtectProc = "invisible";
        ProtectSystem = "strict";
        RemoveIPC = true;
        RestrictAddressFamilies = [
          "AF_INET"
          "AF_INET6"
          "AF_UNIX"
        ];
        RestrictNamespaces = true;
        RestrictRealtime = true;
        RestrictSUIDSGID = true;
        SystemCallArchitectures = "native";
        SystemCallFilter = [
          "@system-service"
          "~@privileged"
          "~@resources"
        ];
        UMask = "0077";
      };
    };
  };
}
