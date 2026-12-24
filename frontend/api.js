(function (global) {
  'use strict';

  const STORAGE_KEY = 'agentcluster_workspace_state_v1';
  const CONFIG_KEY = 'agentcluster_client_config_v1';

  const nowIso = () => new Date().toISOString();
  const uid = (prefix) => `${prefix}_${Math.random().toString(36).slice(2, 10)}${Date.now().toString(36).slice(-4)}`;

  function defaultConfig() {
    return {
      mode: 'mock', // 'mock' | 'live'
      baseUrl: '',
      token: '',
      roleMode: 'admin_user', // 'admin_user' | 'user_only'
    };
  }

  function loadConfig() {
    try {
      return { ...defaultConfig(), ...JSON.parse(localStorage.getItem(CONFIG_KEY) || '{}') };
    } catch {
      return defaultConfig();
    }
  }

  function saveConfig(cfg) {
    localStorage.setItem(CONFIG_KEY, JSON.stringify(cfg));
  }

  function createSeedState() {
    const codexParsed = NixParser.parseAgentNix(NixParser.SAMPLE_CODEX_NIX);
    const douyinParsed = NixParser.parseAgentNix(NixParser.SAMPLE_DOUYIN_NIX);
    const t0 = new Date(Date.now() - 3600 * 1000 * 3).toISOString();
    const t1 = new Date(Date.now() - 3600 * 1000 * 1).toISOString();

    return {
      nextProjectId: 3,
      nextBlueprintId: 3,
      nextRevisionId: 3,
      me: {
        userId: 'usr_default_admin',
        handle: 'admin',
        displayName: '默认管理员',
        platformRoles: ['admin', 'user'],
        personalTenantId: 'ten_default_admin',
      },
      quota: {
        maxInstances: 10,
        maxCpuPercent: 800,
        maxMemoryBytes: 16 * 1024 * 1024 * 1024,
      },
      network: {
        cidr: '10.247.0.16/32',
        reservedPorts: [
          { protocol: 'tcp', port: 8080 },
          { protocol: 'tcp', port: 3000 },
        ],
      },
      usage: {
        requestCount: 18,
        attemptCount: 20,
        pendingAttempts: 0,
        unknownUsageAttempts: 0,
        partialUsageAttempts: 0,
        inputTokensKnown: 14820,
        outputTokensKnown: 4930,
        cacheReadTokensKnown: 2100,
        reasoningTokensKnown: 840,
      },
      projects: [
        { projectId: 1, name: 'default-workspace', createdAt: t0 },
        { projectId: 2, name: 'douyin-analytics', createdAt: t1 },
      ],
      workspaceFiles: [
        {
          path: '/workspace/README.md',
          type: 'file',
          content: '# Workspace\n\n这是当前默认用户（admin && user）的持久化工作区。\n所有挂载到 Agent 容器的 `/workspace` 目录内容都会在这里展示。\n\n## 目录结构\n- `datasets/`：测试数据集\n- `agents-local/`：本地草稿 `agent.nix`\n- `notes/`：调试记录\n',
          updatedAt: t0,
        },
        { path: '/workspace/datasets', type: 'dir', updatedAt: t0 },
        {
          path: '/workspace/datasets/douyin_sample.json',
          type: 'file',
          content: JSON.stringify([
            { id: 'v001', title: 'Rust 并发入门', views: 18420, likes: 1320, comments: 94 },
            { id: 'v002', title: 'NixOS 容器部署实战', views: 29110, likes: 2480, comments: 215 },
            { id: 'v003', title: '多 Agent 协作架构解析', views: 12760, likes: 980, comments: 63 },
          ], null, 2),
          updatedAt: t1,
        },
        { path: '/workspace/agents-local', type: 'dir', updatedAt: t0 },
        {
          path: '/workspace/agents-local/custom-researcher.nix',
          type: 'file',
          content: `{ pkgs, ... }:\n{\n  schemaVersion = 1;\n  metadata = {\n    name = "researcher";\n    displayName = "技术调研助手";\n    version = "0.2.0";\n    description = "整理资料并生成 Markdown 报告";\n  };\n  engine = {\n    type = "codex";\n    package = pkgs.codex;\n    executable = "codex";\n    args = [ "exec" ];\n  };\n  software = with pkgs; [ curl jq python3 ripgrep ];\n  network = {\n    mode = "bridge";\n    internet = true;\n    ports = [\n      { name = "preview"; container = 8080; protocol = "tcp"; editable = true; }\n    ];\n  };\n  environment = {\n    TZ = "Asia/Shanghai";\n    REPORT_LANG = "zh-CN";\n  };\n  instancePolicy = {\n    mode = "per-user";\n    maxInstances = 5;\n    maxConcurrentTasks = 1;\n    idleTimeoutSeconds = 420;\n    destroyOnIdle = true;\n  };\n}`,
          updatedAt: t1,
        },
        { path: '/workspace/notes', type: 'dir', updatedAt: t0 },
        {
          path: '/workspace/notes/debug-checklist.md',
          type: 'file',
          content: '- [ ] 检查 `codex` 可执行文件版本\n- [ ] 检查 `/workspace` 读写权限\n- [ ] 检查 `curl` 与 `jq` 是否就绪\n- [ ] 验证 LLM Gateway 连通性\n',
          updatedAt: t1,
        },
      ],
      blueprints: [
        {
          id: 1,
          blueprintKey: 'codex',
          name: 'Codex 编程助手',
          latestRevisionId: 1,
          parsed: codexParsed,
          extraFiles: {},
          createdAt: t0,
        },
        {
          id: 2,
          blueprintKey: 'douyin-agent',
          name: '抖音数据分析',
          latestRevisionId: 2,
          parsed: douyinParsed,
          extraFiles: { 'AGENTS.md': '# 抖音数据分析 Agent\n遵循只读授权原则分析 /workspace/datasets 中的数据。' },
          createdAt: t1,
        },
      ],
      installations: [
        {
          installationId: 'ins_demo_douyin',
          displayName: '抖音分析 · 默认实例配置',
          blueprintKey: 'douyin-agent',
          blueprintId: 2,
          installedRevisionId: 2,
          latestRevisionId: 2,
          configRevision: 1,
          installedAt: t1,
          overrides: {
            sourceRef: 'default-gateway',
            model: 'gpt-4.1-mini',
            idleTimeoutSeconds: 300,
            destroyOnIdle: true,
            environment: { TZ: 'Asia/Shanghai', DEBUG: '0' },
            ports: {},
          },
        },
      ],
      tasks: [
        {
          taskId: 'tsk_demo_001',
          projectId: 2,
          installationId: 'ins_demo_douyin',
          title: '分析示例抖音视频指标',
          goal: '读取 /workspace/datasets/douyin_sample.json 并输出点赞率最高的内容',
          inputs: [],
          dependsOn: [],
          state: 'delivered',
          verification: 'passed',
          acceptance: 'pending',
          attempts: 1,
          maxAttempts: 3,
          maxDurationSeconds: 900,
          version: 2,
          currentRunId: 'run_demo_001',
          createdBy: 'usr_default_admin',
          requestedBy: 'ui:workspace',
          createdAt: t1,
          updatedAt: t1,
          finishedAt: t1,
        },
      ],
      runs: [
        {
          runId: 'run_demo_001',
          taskId: 'tsk_demo_001',
          generation: 1,
          installationId: 'ins_demo_douyin',
          instanceId: 'inst_dy_9f2a',
          revisionId: 2,
          phase: 'ended',
          outcome: 'succeeded',
          failureCode: null,
          assignedCidr: '10.247.0.16/32',
          containerName: 'ac-admin-douyin-9f2a',
          createdAt: t1,
          provisionedAt: t1,
          executingAt: t1,
          endedAt: t1,
          deadline: null,
        },
      ],
      taskEvents: {
        tsk_demo_001: [
          { taskId: 'tsk_demo_001', seq: 1, type: 'task.queued', runId: null, payload: { projectId: 2 }, createdAt: t1 },
          { taskId: 'tsk_demo_001', seq: 2, type: 'run.provisioned', runId: 'run_demo_001', payload: { containerName: 'ac-admin-douyin-9f2a' }, createdAt: t1 },
          { taskId: 'tsk_demo_001', seq: 3, type: 'run.result', runId: 'run_demo_001', payload: { summary: '已完成 3 条视频数据统计，NixOS 容器部署实战互动率最高。' }, createdAt: t1 },
        ],
      },
      chatMessages: {
        run_demo_001: [
          { role: 'system', text: '实例 ac-admin-douyin-9f2a 已结束 (outcome: succeeded)', ts: t1 },
          { role: 'user', text: '请读取 /workspace/datasets/douyin_sample.json 并输出互动最好的视频。', ts: t1 },
          { role: 'agent', text: '已分析 `/workspace/datasets/douyin_sample.json` 共 3 条记录：\n\n1. **NixOS 容器部署实战**：播放 29,110，点赞 2,480（8.52%），评论 215\n2. **Rust 并发入门**：播放 18,420，点赞 1,320（7.17%），评论 94\n3. **多 Agent 协作架构解析**：播放 12,760，点赞 980（7.68%），评论 63', ts: t1 },
        ],
      },
      auditLog: [
        {
          id: 'aud_001',
          occurredAt: t0,
          actorType: 'user',
          actorId: 'usr_default_admin',
          action: 'blueprint.import',
          targetType: 'blueprint',
          targetId: 'codex',
          outcome: 'succeeded',
          tenantId: 'ten_default_admin',
        },
        {
          id: 'aud_002',
          occurredAt: t1,
          actorType: 'user',
          actorId: 'usr_default_admin',
          action: 'blueprint.import',
          targetType: 'blueprint',
          targetId: 'douyin-agent',
          outcome: 'succeeded',
          tenantId: 'ten_default_admin',
        },
        {
          id: 'aud_003',
          occurredAt: t1,
          actorType: 'user',
          actorId: 'usr_default_admin',
          action: 'installation.create',
          targetType: 'installation',
          targetId: 'ins_demo_douyin',
          outcome: 'succeeded',
          tenantId: 'ten_default_admin',
        },
      ],
    };
  }

  function loadState() {
    try {
      const raw = localStorage.getItem(STORAGE_KEY);
      if (raw) return JSON.parse(raw);
    } catch { /* fall through */ }
    const seed = createSeedState();
    localStorage.setItem(STORAGE_KEY, JSON.stringify(seed));
    return seed;
  }

  class AgentclusterClient {
    constructor() {
      this.config = loadConfig();
      this.state = loadState();
    }

    persist() {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(this.state));
    }

    updateConfig(partial) {
      this.config = { ...this.config, ...partial };
      saveConfig(this.config);
    }

    resetMock() {
      this.state = createSeedState();
      this.persist();
    }

    isLive() {
      return this.config.mode === 'live' && Boolean(this.config.baseUrl.trim());
    }

    getEffectiveRoles() {
      return this.config.roleMode === 'user_only' ? ['user'] : ['admin', 'user'];
    }

    isAdmin() {
      return this.getEffectiveRoles().includes('admin');
    }

    async fetchJson(path, options = {}) {
      const base = this.config.baseUrl.replace(/\/+$/, '');
      const headers = { ...(options.headers || {}) };
      if (options.body && !headers['Content-Type']) headers['Content-Type'] = 'application/json';
      if (this.config.token) headers.Authorization = `Bearer ${this.config.token}`;
      const res = await fetch(`${base}${path}`, {
        ...options,
        headers,
        cache: 'no-store',
      });
      if (!res.ok) {
        const text = await res.text();
        throw new Error(`HTTP ${res.status}: ${text || res.statusText}`);
      }
      return res.status === 204 ? null : res.json();
    }

    audit(action, targetType, targetId, outcome = 'succeeded') {
      this.state.auditLog.unshift({
        id: uid('aud'),
        occurredAt: nowIso(),
        actorType: 'user',
        actorId: this.state.me.userId,
        action,
        targetType,
        targetId: String(targetId),
        outcome,
        tenantId: this.state.me.personalTenantId,
      });
      this.state.auditLog = this.state.auditLog.slice(0, 120);
    }

    async getMe() {
      if (this.isLive()) return this.fetchJson('/api/v1/me');
      return { ...this.state.me, platformRoles: this.getEffectiveRoles() };
    }

    async getResources() {
      if (this.isLive()) return this.fetchJson('/api/v1/me/resources');
      const activeRuns = this.state.runs.filter(r => r.phase !== 'ended');
      return {
        quota: this.state.quota,
        allocatedInstances: activeRuns.length,
        allocatedCpuPercent: activeRuns.length * 100,
        allocatedMemoryBytes: activeRuns.length * 1024 * 1024 * 1024,
      };
    }

    async getNetwork() {
      if (this.isLive()) return this.fetchJson('/api/v1/me/network');
      return this.state.network;
    }

    async getUsageSummary() {
      if (this.isLive()) return this.fetchJson('/api/v1/me/usage/summary');
      return this.state.usage;
    }

    async listProjects() {
      if (this.isLive()) return this.fetchJson('/api/v1/me/projects');
      return this.state.projects;
    }

    async createProject(name) {
      if (this.isLive()) {
        return this.fetchJson('/api/v1/me/projects', { method: 'POST', body: JSON.stringify({ name }) });
      }
      const project = { projectId: this.state.nextProjectId++, name: name.trim(), createdAt: nowIso() };
      this.state.projects.push(project);
      this.audit('project.create', 'project', project.projectId);
      this.persist();
      return project;
    }

    // Workspace files (client-side persisted /workspace representation)
    listWorkspaceFiles() {
      return [...this.state.workspaceFiles].sort((a, b) => {
        if (a.type !== b.type) return a.type === 'dir' ? -1 : 1;
        return a.path.localeCompare(b.path);
      });
    }

    upsertWorkspaceFile(path, content) {
      const normalized = path.startsWith('/workspace') ? path : `/workspace/${path.replace(/^\/+/, '')}`;
      const existing = this.state.workspaceFiles.find(f => f.path === normalized);
      if (existing) {
        existing.content = content;
        existing.updatedAt = nowIso();
      } else {
        this.state.workspaceFiles.push({ path: normalized, type: 'file', content, updatedAt: nowIso() });
      }
      this.audit('workspace.write', 'file', normalized);
      this.persist();
      return normalized;
    }

    createWorkspaceFolder(path) {
      const normalized = path.startsWith('/workspace') ? path : `/workspace/${path.replace(/^\/+/, '')}`;
      if (!this.state.workspaceFiles.some(f => f.path === normalized)) {
        this.state.workspaceFiles.push({ path: normalized, type: 'dir', updatedAt: nowIso() });
        this.audit('workspace.mkdir', 'directory', normalized);
        this.persist();
      }
      return normalized;
    }

    deleteWorkspaceEntry(path) {
      this.state.workspaceFiles = this.state.workspaceFiles.filter(f => f.path !== path && !f.path.startsWith(path + '/'));
      this.audit('workspace.delete', 'file', path);
      this.persist();
    }

    // Blueprints (Agents)
    async listBlueprints() {
      if (this.isLive()) {
        const remote = await this.fetchJson('/api/v1/me/blueprints');
        return remote.map(item => {
          const local = this.state.blueprints.find(b => b.blueprintKey === item.blueprintKey);
          return local ? { ...local, ...item } : {
            ...item,
            parsed: {
              metadata: { name: item.blueprintKey, displayName: item.name, version: 'remote', description: '来自后端蓝图目录' },
              engine: { type: 'codex', executable: 'codex', args: [] },
              software: [],
              skills: [],
              network: { mode: 'bridge', internet: true, ports: [] },
              environment: {},
              llm: { mode: 'gateway', sourceRef: '', model: '' },
              instancePolicy: { mode: 'per-user', maxInstances: 10, maxConcurrentTasks: 1, idleTimeoutSeconds: 300, destroyOnIdle: true },
            },
          };
        });
      }
      return this.state.blueprints;
    }

    async importBlueprint({ blueprintKey, displayName, parsed, extraFiles = {} }) {
      const key = NixParser.slugifyKey(blueprintKey || parsed.metadata.name);
      const name = (displayName || parsed.metadata.displayName || key).trim();
      if (this.isLive()) {
        // Attempt legacy control-plane import endpoint if available
        try {
          await this.fetchJson('/api/v1/agent-blueprints', {
            method: 'POST',
            body: JSON.stringify({
              package: { files: { 'agent.nix': parsed.nixSource, ...extraFiles } },
              settings: {
                network: parsed.network,
                filesystem: { mounts: [], tmpfs: [{ target: '/tmp', size: '128MiB' }], rootReadOnly: true, home: { persistent: true }, workspace: { path: '/workspace', persistent: true } },
                environment: parsed.environment,
                secrets: {},
                llm: parsed.llm,
                databases: [],
                instancePolicy: parsed.instancePolicy,
              },
            }),
          });
        } catch (err) {
          console.warn('Live blueprint import fallback:', err.message);
        }
      }
      const existing = this.state.blueprints.find(b => b.blueprintKey === key);
      const rev = this.state.nextRevisionId++;
      if (existing) {
        existing.name = name;
        existing.latestRevisionId = rev;
        existing.parsed = { ...parsed, metadata: { ...parsed.metadata, name: key, displayName: name } };
        existing.extraFiles = { ...(existing.extraFiles || {}), ...extraFiles };
        this.audit('blueprint.update', 'blueprint', key);
        this.persist();
        return existing;
      }
      const bp = {
        id: this.state.nextBlueprintId++,
        blueprintKey: key,
        name,
        latestRevisionId: rev,
        parsed: { ...parsed, metadata: { ...parsed.metadata, name: key, displayName: name } },
        extraFiles,
        createdAt: nowIso(),
      };
      this.state.blueprints.unshift(bp);
      this.audit('blueprint.import', 'blueprint', key);
      this.persist();
      return bp;
    }

    async deleteBlueprint(blueprint) {
      const key = typeof blueprint === 'string' ? blueprint : blueprint.blueprintKey;
      const id = typeof blueprint === 'object' && blueprint !== null ? blueprint.id : null;
      if (this.isLive()) {
        if (id == null) {
          throw new Error(`缺少蓝图 id，无法从后端删除 ${key}`);
        }
        await this.fetchJson(`/api/v1/agent-blueprints/${encodeURIComponent(id)}`, {
          method: 'DELETE',
        });
      }
      this.state.blueprints = this.state.blueprints.filter(b => b.blueprintKey !== key);
      this.audit('blueprint.delete', 'blueprint', key);
      this.persist();
    }

    // Installations & Settings (Overrides)
    async listInstallations() {
      if (this.isLive()) return this.fetchJson('/api/v1/me/installations');
      return this.state.installations;
    }

    buildDeploymentView(blueprint, overrides = {}, configRevision = 1) {
      const defaults = {
        llm: { sourceRef: blueprint.parsed.llm?.sourceRef || 'default-gateway', model: blueprint.parsed.llm?.model || 'gpt-4.1-mini' },
        network: blueprint.parsed.network || { mode: 'bridge', ports: [], internet: true },
        environment: blueprint.parsed.environment || {},
        instancePolicy: blueprint.parsed.instancePolicy || { idleTimeoutSeconds: 300, destroyOnIdle: true },
      };
      const effective = {
        llm: {
          sourceRef: overrides.sourceRef || defaults.llm.sourceRef,
          model: overrides.model || defaults.llm.model,
        },
        environment: { ...defaults.environment, ...(overrides.environment || {}) },
        ports: { ...(overrides.ports || {}) },
        idleTimeoutSeconds: overrides.idleTimeoutSeconds ?? defaults.instancePolicy.idleTimeoutSeconds,
        destroyOnIdle: overrides.destroyOnIdle ?? defaults.instancePolicy.destroyOnIdle,
      };
      return {
        blueprintRevision: blueprint.latestRevisionId || 1,
        configRevision,
        defaults,
        overrides,
        effective,
      };
    }

    async createInstallation({ blueprintKey, displayName, overrides = {} }) {
      const bp = this.state.blueprints.find(b => b.blueprintKey === blueprintKey);
      if (!bp) throw new Error(`未找到蓝图: ${blueprintKey}`);

      if (this.isLive()) {
        const inst = await this.fetchJson('/api/v1/me/installations', {
          method: 'POST',
          body: JSON.stringify({ blueprintKey, displayName, revisionId: bp.latestRevisionId }),
        });
        if (Object.keys(overrides).length) {
          await this.fetchJson(`/api/v1/me/installations/${encodeURIComponent(inst.installationId)}/settings`, {
            method: 'PUT',
            body: JSON.stringify({
              blueprintRevision: bp.latestRevisionId || 1,
              configRevision: inst.configRevision || 0,
              overrides,
            }),
          });
        }
        return inst;
      }

      const inst = {
        installationId: uid('ins'),
        displayName: displayName || bp.name,
        blueprintKey: bp.blueprintKey,
        blueprintId: bp.id,
        installedRevisionId: bp.latestRevisionId || 1,
        latestRevisionId: bp.latestRevisionId || 1,
        configRevision: 1,
        installedAt: nowIso(),
        overrides: {
          sourceRef: overrides.sourceRef || null,
          model: overrides.model || null,
          idleTimeoutSeconds: overrides.idleTimeoutSeconds ?? null,
          destroyOnIdle: overrides.destroyOnIdle ?? null,
          environment: overrides.environment || {},
          ports: overrides.ports || {},
        },
      };
      this.state.installations.unshift(inst);
      this.audit('installation.create', 'installation', inst.installationId);
      this.persist();
      return inst;
    }

    async deleteInstallation(installationId) {
      if (this.isLive()) {
        return this.fetchJson(`/api/v1/me/installations/${encodeURIComponent(installationId)}`, { method: 'DELETE' });
      }
      this.state.installations = this.state.installations.filter(i => i.installationId !== installationId);
      this.audit('installation.delete', 'installation', installationId);
      this.persist();
    }

    // Tasks & Runs
    async listTasks(stateFilter = '') {
      if (this.isLive()) {
        const q = stateFilter ? `?state=${encodeURIComponent(stateFilter)}` : '';
        return this.fetchJson(`/api/v1/me/tasks${q}`);
      }
      const items = stateFilter
        ? this.state.tasks.filter(t => t.state === stateFilter)
        : this.state.tasks;
      return { items, nextCursor: null };
    }

    async createTaskAndRun({ projectId, installationId, title, goal, maxDurationSeconds = 900, isDebug = false }) {
      if (this.isLive()) {
        return this.fetchJson('/api/v1/me/tasks', {
          method: 'POST',
          body: JSON.stringify({ projectId: Number(projectId), installationId, title, goal, maxDurationSeconds: Number(maxDurationSeconds) }),
        });
      }
      const inst = this.state.installations.find(i => i.installationId === installationId);
      const bp = inst ? this.state.blueprints.find(b => b.blueprintKey === inst.blueprintKey) : null;
      const taskId = uid('tsk');
      const runId = uid('run');
      const instanceId = uid('inst');
      const short = instanceId.slice(-4);
      const now = nowIso();
      const deadline = new Date(Date.now() + Number(maxDurationSeconds) * 1000).toISOString();

      const task = {
        taskId,
        projectId: Number(projectId || this.state.projects[0]?.projectId || 1),
        installationId,
        title: title || '交互调试任务',
        goal: goal || '',
        inputs: [],
        dependsOn: [],
        state: 'running',
        verification: 'pending',
        acceptance: 'pending',
        attempts: 1,
        maxAttempts: 3,
        maxDurationSeconds: Number(maxDurationSeconds),
        version: 1,
        currentRunId: runId,
        createdBy: this.state.me.userId,
        requestedBy: isDebug ? 'admin:debug-panel' : 'ui:workspace',
        createdAt: now,
        updatedAt: now,
        finishedAt: null,
      };
      const run = {
        runId,
        taskId,
        generation: 1,
        installationId,
        instanceId,
        revisionId: bp?.latestRevisionId || 1,
        phase: 'ready',
        outcome: null,
        failureCode: null,
        assignedCidr: this.state.network.cidr,
        containerName: `ac-${this.state.me.handle}-${bp?.blueprintKey || 'agent'}-${short}`,
        createdAt: now,
        provisionedAt: now,
        executingAt: now,
        endedAt: null,
        deadline,
      };
      this.state.tasks.unshift(task);
      this.state.runs.unshift(run);
      this.state.taskEvents[taskId] = [
        { taskId, seq: 1, type: 'task.queued', runId: null, payload: { goal }, createdAt: now },
        { taskId, seq: 2, type: 'run.provisioning', runId, payload: { installationId, revisionId: run.revisionId }, createdAt: now },
        { taskId, seq: 3, type: 'run.ready', runId, payload: { containerName: run.containerName, cidr: run.assignedCidr, mounted: '/workspace' }, createdAt: now },
      ];
      const swList = bp?.parsed?.software?.join(', ') || '无额外软件';
      this.state.chatMessages[runId] = [
        { role: 'system', text: `实例 ${run.containerName} 已就绪（phase: ready · 挂载 /workspace · 软件: ${swList}）`, ts: now },
      ];
      this.state.usage.requestCount += 1;
      this.audit(isDebug ? 'admin.debug_instantiate' : 'task.create', 'run', runId);
      this.persist();
      return { task, run };
    }

    async cancelTask(taskId) {
      if (this.isLive()) return this.fetchJson(`/api/v1/me/tasks/${encodeURIComponent(taskId)}/cancel`, { method: 'POST' });
      const task = this.state.tasks.find(t => t.taskId === taskId);
      if (!task) return null;
      task.state = 'cancelled';
      task.updatedAt = nowIso();
      task.finishedAt = task.updatedAt;
      if (task.currentRunId) {
        const run = this.state.runs.find(r => r.runId === task.currentRunId);
        if (run && run.phase !== 'ended') {
          run.phase = 'ended';
          run.outcome = 'cancelled';
          run.endedAt = nowIso();
          this.appendEvent(taskId, run.runId, 'run.cancelled', { by: this.state.me.userId });
          this.appendChat(run.runId, 'system', `实例 ${run.containerName} 已手动停止 (outcome: cancelled)`);
        }
      }
      this.audit('task.cancel', 'task', taskId);
      this.persist();
      return task;
    }

    async retryTask(taskId) {
      if (this.isLive()) return this.fetchJson(`/api/v1/me/tasks/${encodeURIComponent(taskId)}/retry`, { method: 'POST' });
      const task = this.state.tasks.find(t => t.taskId === taskId);
      if (!task) return null;
      task.state = 'running';
      task.attempts += 1;
      task.updatedAt = nowIso();
      const newRunId = uid('run');
      const prevRun = this.state.runs.find(r => r.runId === task.currentRunId);
      const run = {
        runId: newRunId,
        taskId,
        generation: (prevRun?.generation || 0) + 1,
        installationId: task.installationId,
        instanceId: uid('inst'),
        revisionId: prevRun?.revisionId || 1,
        phase: 'ready',
        outcome: null,
        failureCode: null,
        assignedCidr: this.state.network.cidr,
        containerName: `ac-${this.state.me.handle}-retry-${newRunId.slice(-4)}`,
        createdAt: nowIso(),
        provisionedAt: nowIso(),
        executingAt: nowIso(),
        endedAt: null,
        deadline: null,
      };
      task.currentRunId = newRunId;
      this.state.runs.unshift(run);
      this.state.chatMessages[newRunId] = [
        { role: 'system', text: `第 ${task.attempts} 次尝试 · 实例 ${run.containerName} 已就绪`, ts: nowIso() },
      ];
      this.appendEvent(taskId, newRunId, 'run.ready', { retryAttempt: task.attempts });
      this.audit('task.retry', 'task', taskId);
      this.persist();
      return { task, run };
    }

    async acceptTask(taskId, decision = 'accepted', comment = '') {
      if (this.isLive()) {
        return this.fetchJson(`/api/v1/me/tasks/${encodeURIComponent(taskId)}/acceptance`, {
          method: 'POST',
          body: JSON.stringify({ decision, comment }),
        });
      }
      const task = this.state.tasks.find(t => t.taskId === taskId);
      if (!task) return null;
      task.acceptance = decision;
      task.updatedAt = nowIso();
      this.appendEvent(taskId, task.currentRunId, 'task.acceptance', { decision, comment });
      this.audit('task.acceptance', 'task', taskId);
      this.persist();
      return { task };
    }

    appendEvent(taskId, runId, type, payload = {}) {
      const list = this.state.taskEvents[taskId] || (this.state.taskEvents[taskId] = []);
      const ev = { taskId, seq: list.length + 1, type, runId: runId || null, payload, createdAt: nowIso() };
      list.push(ev);
      return ev;
    }

    appendChat(runId, role, text) {
      const list = this.state.chatMessages[runId] || (this.state.chatMessages[runId] = []);
      const msg = { role, text, ts: nowIso() };
      list.push(msg);
      return msg;
    }

    getChatMessages(runId) {
      return this.state.chatMessages[runId] || [];
    }

    getTaskEvents(taskId) {
      return this.state.taskEvents[taskId] || [];
    }

    async sendDebugMessage(runId, prompt) {
      const run = this.state.runs.find(r => r.runId === runId);
      if (!run) throw new Error('实例不存在');
      if (run.phase === 'ended') throw new Error('实例已结束，请重新实例化');

      this.appendChat(runId, 'user', prompt);
      this.appendEvent(run.taskId, runId, 'debug.prompt', { prompt });
      run.phase = 'executing';
      this.state.usage.requestCount += 1;
      this.state.usage.inputTokensKnown += Math.max(40, prompt.length * 2);
      this.persist();

      // Build helpful contextual debug response
      const inst = this.state.installations.find(i => i.installationId === run.installationId);
      const bp = inst ? this.state.blueprints.find(b => b.blueprintKey === inst.blueprintKey) : null;
      const dep = bp ? this.buildDeploymentView(bp, inst?.overrides || {}, inst?.configRevision || 1) : null;
      const p = prompt.toLowerCase();

      let reply;
      if (p.includes('版本') || p.includes('软件') || p.includes('version') || p.includes('path')) {
        const engine = bp?.parsed?.engine || { executable: 'codex', args: [] };
        const sw = bp?.parsed?.software || [];
        const lines = [
          `$ which ${engine.executable}`,
          `/nix/store/...-${engine.executable}/bin/${engine.executable}`,
          `$ ${engine.executable} --version`,
          `${engine.executable} 1.0.0-nix`,
          ...sw.map(s => `$ ${s} --version\n${s} (installed via pkgs.${s})`),
        ];
        reply = `已执行软件环境检查（容器 \`${run.containerName}\`）：\n\`\`\`bash\n${lines.join('\n')}\n\`\`\`\n全部 ${sw.length + 1} 项声明软件均可用。`;
        this.appendEvent(run.taskId, runId, 'debug.software_probe', { engine: engine.executable, software: sw, ok: true });
      } else if (p.includes('/workspace') || p.includes('文件') || p.includes('目录') || p.includes('ls')) {
        const files = this.listWorkspaceFiles();
        const tree = files.map(f => `${f.type === 'dir' ? 'd' : '-'}  ${f.path}${f.type === 'file' ? `  (${(f.content || '').length} B)` : ''}`).join('\n');
        reply = `当前挂载的 \`/workspace\` 内容（共 ${files.length} 项）：\n\`\`\`text\n${tree}\n\`\`\``;
        this.appendEvent(run.taskId, runId, 'debug.workspace_ls', { count: files.length });
      } else if (p.includes('环境') || p.includes('env') || p.includes('网络') || p.includes('cidr')) {
        const envLines = Object.entries(dep?.effective?.environment || {}).map(([k, v]) => `${k}=${v}`);
        const net = bp?.parsed?.network || { mode: 'bridge', internet: true, ports: [] };
        reply = `当前生效环境与网络配置：\n\`\`\`ini\nMODEL=${dep?.effective?.llm?.model || 'default'}\nSOURCE_REF=${dep?.effective?.llm?.sourceRef || 'default-gateway'}\nCIDR=${run.assignedCidr}\nNETWORK_MODE=${net.mode}\nINTERNET=${net.internet}\n${envLines.join('\n')}\n\`\`\``;
        this.appendEvent(run.taskId, runId, 'debug.env_inspect', { cidr: run.assignedCidr, mode: net.mode });
      } else if (p.includes('自检') || p.includes('诊断') || p.includes('health')) {
        const skills = (bp?.parsed?.skills || []).map(s => s.name).join(', ') || '无';
        reply = `✅ 实例自检通过\n- 容器：\`${run.containerName}\`\n- 蓝图：\`${bp?.blueprintKey || 'unknown'}\` (rev ${run.revisionId})\n- 技能：${skills}\n- 挂载：\`/workspace\` (rw, persistent)\n- LLM 网关：连通（延迟 ~42ms）`;
        this.appendEvent(run.taskId, runId, 'debug.self_check', { status: 'healthy', latencyMs: 42 });
      } else {
        reply = `[${bp?.name || 'Agent'} · ${run.instanceId}] 收到调试指令：「${prompt}」。\n当前处于交互调试模式，我已确认：\n- 引擎可执行文件：\`${bp?.parsed?.engine?.executable || 'codex'}\`\n- 已挂载 \`/workspace\`（${this.state.workspaceFiles.length} 个条目）\n- 如需连接真实模型推理，请在右上角切换为「连接真实后端 API」模式。`;
        this.appendEvent(run.taskId, runId, 'debug.reply', { chars: reply.length });
      }

      this.state.usage.outputTokensKnown += Math.max(60, reply.length);
      this.appendChat(runId, 'agent', reply);
      run.phase = 'ready';
      this.persist();
      return reply;
    }

    async adminListRuns() {
      if (this.isLive()) return this.fetchJson('/api/v1/admin/runs');
      return this.state.runs;
    }

    async adminCancelRun(runId) {
      if (this.isLive()) return this.fetchJson(`/api/v1/admin/runs/${encodeURIComponent(runId)}/cancel`, { method: 'POST' });
      const run = this.state.runs.find(r => r.runId === runId);
      if (!run) return;
      run.phase = 'ended';
      run.outcome = 'cancelled';
      run.endedAt = nowIso();
      const task = this.state.tasks.find(t => t.taskId === run.taskId);
      if (task && task.state !== 'delivered') {
        task.state = 'cancelled';
        task.updatedAt = nowIso();
        task.finishedAt = run.endedAt;
      }
      this.appendEvent(run.taskId, runId, 'admin.run_cancelled', { containerName: run.containerName });
      this.appendChat(runId, 'system', `管理员已停止实例 ${run.containerName}`);
      this.audit('admin.run_cancel', 'run', runId);
      this.persist();
    }

    async adminListUserInstances() {
      if (this.isLive()) return this.fetchJson(`/api/v1/admin/users/${encodeURIComponent(this.state.me.userId)}/instances`);
      return this.state.runs.map(r => ({
        instanceId: r.instanceId,
        installationId: r.installationId,
        state: r.phase === 'ended' ? `ended (${r.outcome})` : r.phase,
        assignedCidr: r.assignedCidr,
        containerName: r.containerName,
      }));
    }

    async adminAuditLog() {
      if (this.isLive()) return this.fetchJson('/api/v1/admin/audit-log');
      return this.state.auditLog;
    }
  }

  global.AgentclusterClient = AgentclusterClient;
})(window);
