{ pkgs, ... }:
{
  schemaVersion = 1;
  metadata = {
    name = "douyin-agent";
    displayName = "抖音数据分析";
    version = "1.0.0";
    description = "分析用户授权的抖音数据";
  };
  engine = {
    type = "codex";
    package = pkgs.codex;
    executable = "codex";
    args = [ "exec" ];
    instructions = ./AGENTS.md;
  };
  skills = [
    {
      name = "douyin-data";
      source = ./skills;
    }
  ];
  software = with pkgs; [
    curl
    jq
  ];
  llm = {
    mode = "gateway";
  };
  network = {
    mode = "bridge";
    internet = true;
  };
  filesystem = {
    rootReadOnly = true;
    home = {
      persistent = true;
    };
    workspace = {
      path = "/workspace";
      persistent = true;
    };
    mounts = [ ];
    tmpfs = [
      {
        target = "/tmp";
        size = "128MiB";
      }
    ];
  };
  environment = {
    TZ = "Asia/Shanghai";
  };
  secrets = { };
  databases = [ ];
  instancePolicy = {
    mode = "per-user";
    maxInstances = 20;
    maxConcurrentTasks = 3;
    idleTimeoutSeconds = 300;
    destroyOnIdle = true;
  };
  resources = {
    cpu = 1;
    memory = "512MiB";
    pids = 128;
  };
}
