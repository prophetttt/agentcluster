(function (global) {
  'use strict';

  const SAMPLE_CODEX_NIX = `{ pkgs, ... }:
{
  schemaVersion = 1;
  network = {
    mode = "bridge";
    ports = [ ];
    internet = true;
  };
  metadata = {
    name = "codex";
    displayName = "Codex 编程助手";
    version = "1.0.0";
    description = "通用代码编写、重构与命令执行 Agent";
  };
  engine = {
    type = "codex";
    package = pkgs.codex;
    executable = "codex";
    args = [ "exec" ];
  };
  software = with pkgs; [
    git
    ripgrep
    curl
    jq
  ];
  environment = {
    TZ = "Asia/Shanghai";
  };
  instancePolicy = {
    mode = "per-user";
    maxInstances = 10;
    maxConcurrentTasks = 1;
    idleTimeoutSeconds = 600;
    destroyOnIdle = true;
  };
}`;

  const SAMPLE_DOUYIN_NIX = `{ pkgs, ... }:
{
  schemaVersion = 1;
  metadata = {
    name = "douyin-agent";
    displayName = "抖音数据分析";
    version = "1.0.0";
    description = "分析用户授权的抖音数据并输出可视化结论";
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
    ports = [ ];
    internet = true;
  };
  filesystem = {
    rootReadOnly = true;
    home = { persistent = true; };
    workspace = {
      path = "/workspace";
      persistent = true;
    };
    mounts = [ ];
    tmpfs = [
      { target = "/tmp"; size = "128MiB"; }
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
    maxConcurrentTasks = 1;
    idleTimeoutSeconds = 300;
    destroyOnIdle = true;
  };
}`;

  function extractBlock(src, key) {
    const re = new RegExp(`\\b${key}\\s*=\\s*\\{`);
    const match = re.exec(src);
    if (!match) return '';
    let i = match.index + match[0].length;
    let depth = 1;
    let inStr = false;
    while (i < src.length && depth > 0) {
      const ch = src[i];
      if (ch === '"' && src[i - 1] !== '\\') inStr = !inStr;
      if (!inStr) {
        if (ch === '{') depth++;
        else if (ch === '}') depth--;
      }
      i++;
    }
    return src.slice(match.index + match[0].length, i - 1);
  }

  function extractString(src, key) {
    const re = new RegExp(`\\b${key}\\s*=\\s*"((?:\\\\.|[^"\\\\])*)"`);
    const m = re.exec(src);
    return m ? m[1].replace(/\\"/g, '"').replace(/\\\\/g, '\\') : null;
  }

  function extractNumber(src, key) {
    const re = new RegExp(`\\b${key}\\s*=\\s*(\\d+)`);
    const m = re.exec(src);
    return m ? Number(m[1]) : null;
  }

  function extractBool(src, key) {
    const re = new RegExp(`\\b${key}\\s*=\\s*(true|false)`);
    const m = re.exec(src);
    return m ? m[1] === 'true' : null;
  }

  function extractArrayRaw(src, key) {
    const re = new RegExp(`\\b${key}\\s*=\\s*(?:with\\s+[\\w.]+;\\s*)?\\[`);
    const match = re.exec(src);
    if (!match) return '';
    let i = match.index + match[0].length;
    let depth = 1;
    let inStr = false;
    while (i < src.length && depth > 0) {
      const ch = src[i];
      if (ch === '"' && src[i - 1] !== '\\') inStr = !inStr;
      if (!inStr) {
        if (ch === '[') depth++;
        else if (ch === ']') depth--;
      }
      i++;
    }
    return src.slice(match.index + match[0].length, i - 1);
  }

  function extractQuotedList(raw) {
    const out = [];
    const re = /"((?:\\.|[^"\\])*)"/g;
    let m;
    while ((m = re.exec(raw)) !== null) out.push(m[1]);
    return out;
  }

  function parseSoftware(src) {
    const raw = extractArrayRaw(src, 'software');
    if (!raw.trim()) return [];
    const cleaned = raw.replace(/#[^\n]*/g, ' ').trim();
    const tokens = cleaned.match(/[A-Za-z0-9_.+-]+/g) || [];
    return [...new Set(tokens.map(t => t.replace(/^pkgs\./, '')).filter(Boolean))];
  }

  function parseSkills(src) {
    const raw = extractArrayRaw(src, 'skills');
    if (!raw.trim()) return [];
    const skills = [];
    const blockRe = /\{([^{}]*)\}/g;
    let m;
    while ((m = blockRe.exec(raw)) !== null) {
      const name = extractString(m[1], 'name');
      const sourceMatch = /\bsource\s*=\s*([^\s;]+)/.exec(m[1]);
      if (name) skills.push({ name, source: sourceMatch ? sourceMatch[1] : './skills' });
    }
    return skills;
  }

  function parsePorts(networkBlock) {
    const raw = extractArrayRaw(networkBlock, 'ports');
    if (!raw.trim()) return [];
    const ports = [];
    const blockRe = /\{([^{}]*)\}/g;
    let m;
    while ((m = blockRe.exec(raw)) !== null) {
      const b = m[1];
      const name = extractString(b, 'name') || `port-${ports.length + 1}`;
      const container = extractNumber(b, 'container') || extractNumber(b, 'port') || 8080;
      const protocol = extractString(b, 'protocol') || 'tcp';
      const editable = extractBool(b, 'editable');
      ports.push({ name, container, protocol, editable: editable !== false });
    }
    return ports;
  }

  function parseEnvironment(src) {
    const envBlock = extractBlock(src, 'environment');
    const env = {};
    if (!envBlock) return env;
    const re = /^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=\s*"((?:\\.|[^"\\\\])*)"\s*;/gm;
    let m;
    while ((m = re.exec(envBlock)) !== null) {
      env[m[1]] = m[2];
    }
    return env;
  }

  function parseAgentNix(source) {
    if (typeof source !== 'string' || !source.trim()) {
      throw new Error('agent.nix 内容不能为空');
    }
    const clean = source.replace(/#[^\n]*/g, '');
    if (!clean.includes('{') || !clean.includes('}')) {
      throw new Error('未检测到有效的 Nix 属性集 { ... }');
    }

    const metaBlock = extractBlock(clean, 'metadata');
    const engineBlock = extractBlock(clean, 'engine');
    const netBlock = extractBlock(clean, 'network');
    const policyBlock = extractBlock(clean, 'instancePolicy');
    const fsBlock = extractBlock(clean, 'filesystem');
    const wsBlock = extractBlock(fsBlock, 'workspace');

    const name = extractString(metaBlock, 'name') || 'custom-agent';
    const displayName = extractString(metaBlock, 'displayName') || name;
    const version = extractString(metaBlock, 'version') || '1.0.0';
    const description = extractString(metaBlock, 'description') || '通过 agent.nix 导入的 Agent';

    const engineType = extractString(engineBlock, 'type') || 'codex';
    const executable = extractString(engineBlock, 'executable') || engineType;
    const argsRaw = extractArrayRaw(engineBlock, 'args');
    const args = extractQuotedList(argsRaw);
    const instructionsMatch = /\binstructions\s*=\s*([^\s;]+)/.exec(engineBlock);

    const software = parseSoftware(clean);
    const skills = parseSkills(clean);
    const ports = parsePorts(netBlock);
    const environment = parseEnvironment(clean);

    const network = {
      mode: extractString(netBlock, 'mode') || 'bridge',
      internet: extractBool(netBlock, 'internet') ?? true,
      ports,
    };

    const instancePolicy = {
      mode: extractString(policyBlock, 'mode') || 'per-user',
      maxInstances: extractNumber(policyBlock, 'maxInstances') ?? 10,
      maxConcurrentTasks: extractNumber(policyBlock, 'maxConcurrentTasks') ?? 1,
      idleTimeoutSeconds: extractNumber(policyBlock, 'idleTimeoutSeconds') ?? 300,
      destroyOnIdle: extractBool(policyBlock, 'destroyOnIdle') ?? true,
    };

    const workspacePath = extractString(wsBlock, 'path') || '/workspace';
    const workspacePersistent = extractBool(wsBlock, 'persistent') ?? true;

    return {
      schemaVersion: extractNumber(clean, 'schemaVersion') ?? 1,
      metadata: { name, displayName, version, description },
      engine: {
        type: engineType,
        executable,
        args,
        instructions: instructionsMatch ? instructionsMatch[1] : null,
      },
      software,
      skills,
      network,
      filesystem: {
        workspace: { path: workspacePath, persistent: workspacePersistent },
        rootReadOnly: extractBool(fsBlock, 'rootReadOnly') ?? true,
      },
      environment,
      llm: { mode: 'gateway', sourceRef: 'default-gateway', model: 'gpt-4.1-mini' },
      instancePolicy,
      nixSource: source,
    };
  }

  function slugifyKey(raw) {
    return String(raw || 'custom-agent')
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9._-]+/g, '-')
      .replace(/^-+|-+$/g, '') || 'custom-agent';
  }

  global.NixParser = {
    SAMPLE_CODEX_NIX,
    SAMPLE_DOUYIN_NIX,
    parseAgentNix,
    slugifyKey,
  };
})(window);
