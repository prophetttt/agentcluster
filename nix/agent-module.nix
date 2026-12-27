{ lib, ... }:
let
  inherit (lib) mkOption types;
  required = type: mkOption { inherit type; };
  option = type: default: mkOption { inherit type default; };
  record = options: types.submodule { inherit options; };
  id = types.strMatching "[a-zA-Z0-9_-][a-zA-Z0-9._-]*";
  size = types.strMatching "[1-9][0-9]*(KiB|MiB|GiB)";
  volume = {
    persistent = option types.bool true;
    quota = option (types.nullOr size) null;
  };
in
{
  options = {
    schemaVersion = required (types.enum [ 1 ]);
    metadata = {
      name = required id;
      version = required id;
      displayName = option types.str "";
      description = option types.str "";
      author = option types.str "";
    };
    engine = {
      type = required id;
      package = required types.package;
      executable = required id;
      args = option (types.listOf types.str) [ ];
      instructions = option (types.nullOr types.path) null;
    };
    listeners = option (types.attrsOf (record {
      package = required types.package;
      executable = required id;
      args = option (types.listOf types.str) [ ];
      events = required (types.nonEmptyListOf id);
      restartSec = option types.ints.positive 10;
    })) { };
    skills = option (types.listOf (record {
      name = required id;
      source = required types.path;
    })) [ ];
    software = option (types.listOf types.package) [ ];
    llm = {
      mode = option (types.enum [
        "gateway"
        "runtime"
        "builtin"
      ]) "gateway";
      sourceRef = option (types.nullOr id) null;
      model = option (types.nullOr types.str) null;
    };
    network = {
      mode = option (types.enum [
        "bridge"
        "host"
        "none"
      ]) "bridge";
      internet = option types.bool true;
      dns = option (types.listOf types.str) [ ];
      ports = option (types.listOf (record {
        container = required types.port;
        name = option (types.nullOr id) null;
        environment = option (types.nullOr types.str) null;
        editable = option types.bool false;
        protocol = option (types.enum [
          "tcp"
          "udp"
        ]) "tcp";
        host = option (types.enum [ "auto" ]) "auto";
      })) [ ];
    };
    filesystem = {
      rootReadOnly = option types.bool true;
      home = option (record volume) { };
      workspace = option (record (volume // { path = option types.str "/workspace"; })) { };
      mounts = option (types.listOf (record {
        sourceRef = required id;
        target = required types.str;
        mode = option (types.enum [
          "ro"
          "rw"
        ]) "ro";
      })) [ ];
      tmpfs = option (types.listOf (record {
        target = required types.str;
        size = required size;
      })) [ ];
    };
    environment = option (types.attrsOf types.str) { };
    secrets = option (types.attrsOf (record {
      secretRef = required id;
    })) { };
    databases = option (types.listOf (record {
      assetRef = required id;
      access = option (types.enum [
        "read-only"
        "read-write"
      ]) "read-only";
      env = required id;
    })) [ ];
    instancePolicy = {
      mode = option (types.enum [
        "per-user"
        "per-task"
      ]) "per-user";
      maxInstances = option types.ints.positive 20;
      maxConcurrentTasks = option types.ints.positive 1;
      idleTimeoutSeconds = option types.ints.unsigned 600;
      destroyOnIdle = option types.bool true;
    };
    lifecycle = lib.genAttrs [ "onCreate" "onStart" "onStop" ] (
      _: option (types.nullOr (types.either types.path types.str)) null
    );
  };
}
