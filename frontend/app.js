(function () {
  'use strict';

  const client = new AgentclusterClient();
  const $ = (id) => document.getElementById(id);
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

  const ui = {
    view: 'workspace',
    selectedProjectId: null,
    activeRunId: null,
    activeDbgTab: 'software',
    customizingBlueprint: null,
    importExtraFiles: {},
    cache: {
      me: null,
      resources: null,
      network: null,
      usage: null,
      projects: [],
      blueprints: [],
      installations: [],
      sources: [],
      tasks: [],
      runs: [],
      auditLog: [],
      adminInstances: [],
      activeEvents: [],
      activeResult: null,
    },
  };

  function toast(message, kind = '') {
    const stack = $('toast-stack');
    const el = document.createElement('div');
    el.className = `toast ${kind}`;
    el.textContent = message;
    stack.append(el);
    setTimeout(() => el.remove(), 3600);
  }

  function formatBytes(bytes) {
    if (!bytes) return '0 B';
    const gb = bytes / (1024 ** 3);
    if (gb >= 1) return `${gb.toFixed(gb % 1 === 0 ? 0 : 1)} GiB`;
    return `${(bytes / (1024 ** 2)).toFixed(0)} MiB`;
  }

  function formatTime(iso) {
    if (!iso) return '—';
    const d = new Date(iso);
    if (Number.isNaN(d.getTime())) return iso;
    return d.toLocaleString('zh-CN', { month: '2-digit', day: '2-digit', hour: '2-digit', minute: '2-digit', second: '2-digit' });
  }

  const VIEW_META = {
    workspace: ['Workspace 工作区', '全部数据来自后端 /api/v1/me/** 接口'],
    agents: ['Agent 蓝图与导入', '通过后端 /api/v1/agent-blueprints/preview 解析并导入'],
    tasks: ['任务与运行', 'GET /api/v1/me/tasks · 支持重试、取消、验收'],
    debug: ['Run 调试台（管理员专用）', '创建安装、派发任务、查看真实 Run 状态、事件流与结果'],
    audit: ['审计与实例', 'GET /api/v1/admin/users/{userId}/instances & /api/v1/admin/audit-log'],
  };

  function switchView(view) {
    ui.view = view;
    document.querySelectorAll('.nav-item[data-view]').forEach((btn) => {
      btn.classList.toggle('active', btn.dataset.view === view);
    });
    document.querySelectorAll('.view').forEach((panel) => {
      panel.classList.toggle('active', panel.dataset.viewPanel === view);
    });
    const [title, sub] = VIEW_META[view] || VIEW_META.workspace;
    $('page-title').textContent = title;
    $('page-subtitle').textContent = sub;
    document.querySelector('.sidebar')?.classList.remove('open');
    renderCurrentView();
  }

  function setBackendError(err) {
    const banner = $('backend-error-banner');
    if (!err) {
      banner.hidden = true;
      return;
    }
    banner.hidden = false;
    $('backend-error-text').textContent = `${err.message}（目标：${client.getBaseUrl() || window.location.origin}）`;
  }

  async function refreshAll() {
    const badge = $('api-mode-btn');
    try {
      const me = await client.getMe();
      ui.cache.me = me;
      setBackendError(null);

      const [resources, network, usage, projects, blueprints, installations, sources, tasksPage] = await Promise.all([
        client.getResources().catch(() => null),
        client.getNetwork().catch(() => null),
        client.getUsageSummary().catch(() => null),
        client.listProjects().catch(() => []),
        client.listBlueprints().catch(() => []),
        client.listInstallations().catch(() => []),
        client.fetchJson('/api/v1/llm-sources').catch(() => []),
        client.listTasks({ state: $('task-state-filter')?.value || '' }).catch(() => ({ items: [] })),
      ]);

      ui.cache.resources = resources;
      ui.cache.network = network;
      ui.cache.usage = usage;
      ui.cache.projects = projects || [];
      ui.cache.blueprints = blueprints || [];
      ui.cache.installations = installations || [];
      ui.cache.sources = sources || [];
      ui.cache.tasks = tasksPage?.items || [];

      if (client.isAdmin()) {
        const [runs, auditLog, adminInstances] = await Promise.all([
          client.adminListRuns().catch(() => []),
          client.adminAuditLog().catch(() => []),
          client.adminListUserInstances(me.userId).catch(() => []),
        ]);
        ui.cache.runs = runs || [];
        ui.cache.auditLog = auditLog || [];
        ui.cache.adminInstances = adminInstances || [];
      } else {
        ui.cache.runs = [];
        ui.cache.auditLog = [];
        ui.cache.adminInstances = [];
      }

      if (!ui.activeRunId && ui.cache.runs.length) {
        const live = ui.cache.runs.find((r) => r.phase !== 'ended');
        ui.activeRunId = (live || ui.cache.runs[0]).runId;
      }
      if (!ui.cache.projects.some((p) => p.projectId === ui.selectedProjectId)) {
        ui.selectedProjectId = ui.cache.projects[0]?.projectId ?? null;
      }

      badge.classList.add('live');
      $('api-mode-text').textContent = `已连接 · ${client.getBaseUrl() || '同源'}`;

      if (ui.activeRunId) await loadActiveRunDetails();
    } catch (err) {
      badge.classList.remove('live');
      $('api-mode-text').textContent = '未连接后端';
      setBackendError(err);
      toast(`后端连接失败：${err.message}`, 'error');
    }

    renderChrome();
    renderCurrentView();
  }

  async function loadActiveRunDetails() {
    const run = ui.cache.runs.find((r) => r.runId === ui.activeRunId);
    if (!run) {
      ui.cache.activeEvents = [];
      ui.cache.activeResult = null;
      return;
    }
    const shouldFetchResult = run.phase === 'ended' && run.outcome === 'succeeded';
    const [events, result] = await Promise.all([
      run.taskId ? client.listTaskEvents(run.taskId).catch(() => []) : [],
      shouldFetchResult ? client.getRunResult(run.runId).catch(() => null) : null,
    ]);
    ui.cache.activeEvents = events || [];
    ui.cache.activeResult = result || null;
  }

  function renderChrome() {
    const me = ui.cache.me;
    const isAdmin = client.isAdmin();
    const rolesText = (me?.platformRoles || []).join(' · ') || '—';

    $('user-display-name').textContent = me?.displayName || '未连接';
    $('user-roles-text').textContent = me ? rolesText : '请先连接后端';
    $('user-avatar').textContent = me ? (isAdmin ? 'AD' : 'US') : '—';
    $('ws-user-handle').textContent = me?.handle || '—';
    $('ws-user-roles').textContent = me ? `权限：${(me.platformRoles || []).join(', ')}` : '尚未连接到后端';

    $('nav-agent-count').textContent = String(ui.cache.blueprints.length);
    $('nav-task-count').textContent = String(ui.cache.tasks.length);
    const activeRunsCount = ui.cache.runs.filter((r) => r.phase !== 'ended').length;
    $('nav-live-dot').hidden = activeRunsCount === 0;

    const res = ui.cache.resources;
    if (res?.quota) {
      const q = res.quota;
      $('quota-cidr').textContent = ui.cache.network?.cidr || '未分配';
      const instPct = Math.min(100, (res.allocatedInstances / Math.max(1, q.maxInstances)) * 100);
      const cpuPct = Math.min(100, (res.allocatedCpuPercent / Math.max(1, q.maxCpuPercent)) * 100);
      const memPct = Math.min(100, (res.allocatedMemoryBytes / Math.max(1, q.maxMemoryBytes)) * 100);
      $('quota-inst-bar').style.width = `${instPct}%`;
      $('quota-cpu-bar').style.width = `${cpuPct}%`;
      $('quota-mem-bar').style.width = `${memPct}%`;
      $('quota-inst-text').textContent = `${res.allocatedInstances} / ${q.maxInstances}`;
      $('quota-cpu-text').textContent = `${res.allocatedCpuPercent}% / ${q.maxCpuPercent}%`;
      $('quota-mem-text').textContent = `${formatBytes(res.allocatedMemoryBytes)} / ${formatBytes(q.maxMemoryBytes)}`;
    } else {
      $('quota-cidr').textContent = '—';
    }

    $('debug-lock-banner').hidden = !me || isAdmin;
    $('debug-workspace').hidden = !isAdmin;
    $('audit-lock-banner').hidden = !me || isAdmin;
    $('audit-content').hidden = !isAdmin;
  }

  function renderCurrentView() {
    if (ui.view === 'workspace') renderWorkspace();
    else if (ui.view === 'agents') renderAgentsView();
    else if (ui.view === 'tasks') renderTasksView();
    else if (ui.view === 'debug') renderDebugView();
    else if (ui.view === 'audit') renderAuditView();
  }

  /* ==================== WORKSPACE VIEW ==================== */
  function renderWorkspace() {
    const net = ui.cache.network;
    const usage = ui.cache.usage || {};
    $('ws-network-cidr').textContent = net?.cidr || '未分配';
    $('ws-network-ports').textContent = `已预留端口 ${(net?.reservedPorts || []).length} 个`;
    $('ws-blueprint-count').textContent = String(ui.cache.blueprints.length);
    $('ws-installed-count').textContent = `已安装 ${ui.cache.installations.length} 个`;
    const totalTokens = (usage.inputTokensKnown || 0) + (usage.outputTokensKnown || 0);
    $('ws-token-count').textContent = totalTokens.toLocaleString('zh-CN');
    $('ws-req-count').textContent = `请求 ${usage.requestCount || 0} 次`;

    renderProjects();
    renderMiniInstallations();
    renderWorkspaceAgents();
  }

  function renderProjects() {
    const box = $('ws-project-list');
    box.innerHTML = '';
    if (!ui.cache.projects.length) {
      box.innerHTML = `<div class="empty-state">后端暂无项目</div>`;
      return;
    }
    for (const p of ui.cache.projects) {
      const el = document.createElement('div');
      el.className = `project-item ${p.projectId === ui.selectedProjectId ? 'active' : ''}`;
      el.innerHTML = `<div><strong>${esc(p.name)}</strong><small>#${p.projectId} · ${formatTime(p.createdAt)}</small></div><button class="btn ghost small" type="button">${p.projectId === ui.selectedProjectId ? '当前项目' : '切换'}</button>`;
      el.querySelector('button').onclick = () => { ui.selectedProjectId = p.projectId; renderProjects(); };
      box.append(el);
    }
  }

  function renderMiniInstallations() {
    const box = $('ws-installation-list');
    box.innerHTML = '';
    if (!ui.cache.installations.length) {
      box.innerHTML = `<div class="empty-state">后端暂无安装配置</div>`;
      return;
    }
    for (const inst of ui.cache.installations) {
      const el = document.createElement('div');
      el.className = 'mini-inst';
      el.innerHTML = `
        <div style="min-width:0">
          <strong>${esc(inst.displayName)}</strong>
          <small>${esc(inst.blueprintKey)} · rev ${inst.installedRevisionId} · cfg ${inst.configRevision}</small>
        </div>
        <div class="actions">
          <button class="btn ghost small" data-act="cfg" type="button">配置</button>
          <button class="btn secondary small" data-act="run" type="button">派发任务</button>
          <button class="btn danger ghost small" data-act="del" type="button">卸载</button>
        </div>
      `;
      el.querySelector('[data-act="cfg"]').onclick = () => openInstallationSettingsDrawer(inst);
      el.querySelector('[data-act="run"]').onclick = async () => {
        if (ui.selectedProjectId == null) { toast('请先创建一个项目', 'error'); return; }
        const goal = prompt('输入任务目标 (goal)：', `运行 ${inst.displayName}`);
        if (!goal?.trim()) return;
        try {
          const task = await client.createTask({
            projectId: ui.selectedProjectId,
            installationId: inst.installationId,
            title: `${inst.displayName}`,
            goal: goal.trim(),
          });
          toast(`已创建任务 ${task.taskId}`, 'success');
          if (task.currentRunId) ui.activeRunId = task.currentRunId;
          await refreshAll();
        } catch (err) {
          toast(`创建任务失败：${err.message}`, 'error');
        }
      };
      el.querySelector('[data-act="del"]').onclick = async () => {
        if (!confirm(`确定卸载 ${inst.displayName}？`)) return;
        try {
          await client.deleteInstallation(inst.installationId);
          toast('已卸载', 'success');
          await refreshAll();
        } catch (err) {
          toast(`卸载失败：${err.message}`, 'error');
        }
      };
      box.append(el);
    }
  }

  function renderWorkspaceAgents() {
    const grid = $('ws-agent-grid');
    const q = ($('ws-agent-search')?.value || '').trim().toLowerCase();
    const list = ui.cache.blueprints.filter((bp) => {
      if (!q) return true;
      return `${bp.name} ${bp.blueprintKey} ${bp.streamLoopEngine || ''}`.toLowerCase().includes(q);
    });
    grid.innerHTML = '';
    if (!list.length) {
      grid.innerHTML = `<div class="empty-state">后端暂无蓝图，请先导入 agent.nix</div>`;
      return;
    }
    for (const bp of list) {
      const card = document.createElement('article');
      card.className = 'agent-card';
      const iconCls = bp.blueprintKey.includes('douyin') ? 'douyin' : bp.blueprintKey.includes('codex') ? 'codex' : '';
      card.innerHTML = `
        <div class="agent-card-top">
          <div class="agent-icon ${iconCls}">${esc((bp.name || 'A').slice(0, 1).toUpperCase())}</div>
          <div class="agent-card-title">
            <h3>${esc(bp.name)}</h3>
            <small>${esc(bp.blueprintKey)} · #${bp.id} · rev ${bp.latestRevisionId ?? '—'}</small>
          </div>
          <span class="tag blue">${esc(bp.streamLoopEngine || '—')}</span>
        </div>
        <div class="tag-row">
          <span class="tag green">${esc(bp.networkMode || '—')}</span>
          <span class="tag">${esc(bp.filesystemMode || '—')}</span>
          ${bp.llmSourceId ? `<span class="tag purple">${esc(bp.llmSourceId)}</span>` : ''}
        </div>
        <div class="agent-card-foot">
          <button class="btn ghost small" data-action="debug" type="button">调试台</button>
          <button class="btn primary small" data-action="customize" type="button">个性化并安装</button>
        </div>
      `;
      card.querySelector('[data-action="customize"]').onclick = () => openCustomizeDrawer(bp);
      card.querySelector('[data-action="debug"]').onclick = () => {
        if (!client.isAdmin()) { toast('调试面板仅限管理员访问', 'error'); return; }
        switchView('debug');
        $('dbg-blueprint-select').value = bp.blueprintKey;
      };
      grid.append(card);
    }
  }

  /* ==================== CUSTOMIZE DRAWER ==================== */
  function populateSourceSelect(selectedValue = '') {
    const sel = $('cust-source');
    sel.replaceChildren(new Option('跟随蓝图默认', ''));
    for (const s of ui.cache.sources) {
      sel.add(new Option(`${s.name} (${s.id})`, s.id));
    }
    sel.value = selectedValue || '';
  }

  async function openCustomizeDrawer(bp) {
    ui.customizingBlueprint = bp;
    ui.editingInstallation = null;
    $('cust-title').textContent = bp.name;
    $('cust-subtitle').textContent = `${bp.blueprintKey} · #${bp.id} · rev ${bp.latestRevisionId ?? 1}`;
    $('cust-summary-strip').innerHTML = `
      <span><strong>引擎：</strong>${esc(bp.streamLoopEngine || '—')}</span>
      <span><strong>网络：</strong>${esc(bp.networkMode || '—')}</span>
      <span><strong>文件系统：</strong>${esc(bp.filesystemMode || '—')}</span>
    `;
    $('cust-display-name').value = bp.name;
    $('cust-display-name').disabled = false;
    $('cust-project').innerHTML = ui.cache.projects.map((p) => `<option value="${p.projectId}" ${p.projectId === ui.selectedProjectId ? 'selected' : ''}>${esc(p.name)}</option>`).join('');
    $('cust-model').value = '';
    populateSourceSelect('');
    $('cust-idle').value = '';
    $('cust-destroy').value = '';
    $('cust-goal').value = '';
    $('cust-env-rows').innerHTML = '';
    $('cust-port-rows').innerHTML = `<div class="note-line">创建安装后可读取蓝图声明端口并进行覆盖</div>`;

    updateCustPreview();
    $('customize-backdrop').hidden = false;
    $('customize-drawer').hidden = false;
  }

  async function openInstallationSettingsDrawer(inst) {
    try {
      const deployment = await client.getSettings(inst.installationId);
      const bp = ui.cache.blueprints.find((b) => b.blueprintKey === inst.blueprintKey) || {
        blueprintKey: inst.blueprintKey,
        name: inst.displayName,
        latestRevisionId: inst.latestRevisionId,
      };
      ui.customizingBlueprint = bp;
      ui.editingInstallation = { inst, deployment };
      $('cust-title').textContent = inst.displayName;
      $('cust-subtitle').textContent = `${inst.installationId} · blueprintRev ${deployment.blueprintRevision} · configRev ${deployment.configRevision}`;
      $('cust-summary-strip').innerHTML = `
        <span><strong>蓝图：</strong>${esc(inst.blueprintKey)}</span>
        <span><strong>当前模型：</strong>${esc(deployment.effective?.llm?.model || '—')}</span>
        <span><strong>Source：</strong>${esc(deployment.effective?.llm?.sourceRef || '—')}</span>
      `;
      $('cust-display-name').value = inst.displayName;
      $('cust-display-name').disabled = true;
      $('cust-project').innerHTML = ui.cache.projects.map((p) => `<option value="${p.projectId}" ${p.projectId === ui.selectedProjectId ? 'selected' : ''}>${esc(p.name)}</option>`).join('');
      $('cust-model').value = deployment.overrides?.model || '';
      populateSourceSelect(deployment.overrides?.sourceRef || '');
      $('cust-idle').value = deployment.overrides?.idleTimeoutSeconds ?? '';
      $('cust-destroy').value = deployment.overrides?.destroyOnIdle == null ? '' : String(deployment.overrides.destroyOnIdle);
      $('cust-goal').value = '';

      const envBox = $('cust-env-rows');
      envBox.innerHTML = '';
      for (const [k, v] of Object.entries(deployment.overrides?.environment || {})) {
        addEnvRow(envBox, k, v);
      }

      const portBox = $('cust-port-rows');
      portBox.innerHTML = '';
      const ports = deployment.defaults?.network?.ports || [];
      if (!ports.length) {
        portBox.innerHTML = `<div class="note-line">此蓝图未声明监听端口</div>`;
      } else {
        for (const p of ports) {
          const row = document.createElement('div');
          row.className = 'kv-row';
          const current = deployment.overrides?.ports?.[p.name] ?? '';
          row.innerHTML = `
            <input type="text" value="${esc(p.name || '')}" readonly>
            <input type="number" min="1" max="65535" data-port-name="${esc(p.name || '')}" placeholder="默认 ${p.container}" value="${esc(current)}" ${p.editable ? '' : 'disabled'}>
            <span class="pill">${esc(p.protocol)}</span>
          `;
          row.querySelector('input[type="number"]').oninput = updateCustPreview;
          portBox.append(row);
        }
      }

      updateCustPreview();
      $('customize-backdrop').hidden = false;
      $('customize-drawer').hidden = false;
    } catch (err) {
      toast(`读取配置失败：${err.message}`, 'error');
    }
  }

  function addEnvRow(container, key = '', value = '') {
    const row = document.createElement('div');
    row.className = 'kv-row';
    row.innerHTML = `
      <input type="text" placeholder="KEY" value="${esc(key)}" data-env-k>
      <input type="text" placeholder="VALUE" value="${esc(value)}" data-env-v>
      <button class="btn danger ghost small" type="button">移除</button>
    `;
    row.querySelector('button').onclick = () => { row.remove(); updateCustPreview(); };
    row.querySelectorAll('input').forEach((inp) => { inp.oninput = updateCustPreview; });
    container.append(row);
  }

  function readCustOverrides() {
    const environment = {};
    document.querySelectorAll('#cust-env-rows .kv-row').forEach((row) => {
      const k = row.querySelector('[data-env-k]')?.value.trim();
      const v = row.querySelector('[data-env-v]')?.value ?? '';
      if (k) environment[k] = v;
    });
    const ports = {};
    document.querySelectorAll('#cust-port-rows [data-port-name]').forEach((inp) => {
      const name = inp.dataset.portName;
      if (name && inp.value) ports[name] = Number(inp.value);
    });
    const idleVal = $('cust-idle').value;
    const destroyVal = $('cust-destroy').value;
    return {
      sourceRef: $('cust-source').value || null,
      model: $('cust-model').value.trim() || null,
      idleTimeoutSeconds: idleVal === '' ? null : Number(idleVal),
      destroyOnIdle: destroyVal === '' ? null : destroyVal === 'true',
      environment,
      ports,
    };
  }

  function updateCustPreview() {
    const bp = ui.customizingBlueprint;
    if (!bp) return;
    const payload = ui.editingInstallation
      ? {
          PUT_settings: {
            blueprintRevision: ui.editingInstallation.deployment.blueprintRevision,
            configRevision: ui.editingInstallation.deployment.configRevision,
            overrides: readCustOverrides(),
          },
        }
      : {
          POST_installations: {
            blueprintKey: bp.blueprintKey,
            displayName: $('cust-display-name').value.trim() || bp.name,
            revisionId: bp.latestRevisionId,
          },
          PUT_settings_overrides: readCustOverrides(),
        };
    $('cust-json-preview').textContent = JSON.stringify(payload, null, 2);
  }

  function closeCustomizeDrawer() {
    $('customize-backdrop').hidden = true;
    $('customize-drawer').hidden = true;
    ui.customizingBlueprint = null;
    ui.editingInstallation = null;
  }

  async function saveCustomized(mode) {
    const bp = ui.customizingBlueprint;
    if (!bp) return;
    const displayName = $('cust-display-name').value.trim() || bp.name;
    const projectId = $('cust-project').value || ui.selectedProjectId;
    const goal = $('cust-goal').value.trim();
    const overrides = readCustOverrides();

    try {
      let inst;
      if (ui.editingInstallation) {
        const { inst: existing, deployment } = ui.editingInstallation;
        await client.putSettings(existing.installationId, {
          blueprintRevision: deployment.blueprintRevision,
          configRevision: deployment.configRevision,
          overrides,
        });
        inst = existing;
      } else {
        inst = await client.createInstallation({
          blueprintKey: bp.blueprintKey,
          displayName,
          revisionId: bp.latestRevisionId,
          overrides,
        });
      }

      if (mode === 'save-only') {
        toast(`已保存安装配置 ${inst.installationId}`, 'success');
        closeCustomizeDrawer();
        await refreshAll();
        return;
      }
      if (!projectId) {
        toast('安装已保存；请先创建项目后再派发任务', 'error');
        closeCustomizeDrawer();
        await refreshAll();
        return;
      }
      const task = await client.createTask({
        projectId: Number(projectId),
        installationId: inst.installationId,
        title: `${displayName}`,
        goal: goal || `运行 ${displayName}`,
      });
      if (task.currentRunId) ui.activeRunId = task.currentRunId;
      closeCustomizeDrawer();
      toast(`已创建任务 ${task.taskId}（${task.state}）`, 'success');
      await refreshAll();
      if (mode === 'debug' && client.isAdmin()) switchView('debug');
      else switchView('tasks');
    } catch (err) {
      toast(`操作失败：${err.message}`, 'error');
    }
  }

  /* ==================== AGENTS & IMPORT VIEW ==================== */
  function renderAgentsView() {
    const list = $('agents-blueprint-list');
    $('agents-list-count').textContent = `${ui.cache.blueprints.length} 个`;
    list.innerHTML = '';
    if (!ui.cache.blueprints.length) {
      list.innerHTML = `<div class="empty-state">后端暂无蓝图</div>`;
      return;
    }
    for (const bp of ui.cache.blueprints) {
      const item = document.createElement('div');
      item.className = 'bp-item';
      item.innerHTML = `
        <div class="bp-item-top">
          <div>
            <strong>${esc(bp.name)}</strong>
            <small>${esc(bp.blueprintKey)} · #${bp.id} · rev ${bp.latestRevisionId ?? '—'}</small>
          </div>
          <span class="tag blue">${esc(bp.streamLoopEngine || '—')}</span>
        </div>
        <div class="actions right">
          <button class="btn ghost small" data-act="nix" type="button">查看 Nix</button>
          <button class="btn secondary small" data-act="customize" type="button">个性化并安装</button>
          <button class="btn danger ghost small" data-act="delete" type="button">删除</button>
        </div>
      `;
      item.querySelector('[data-act="nix"]').onclick = async () => {
        try {
          const detail = await client.getBlueprintDetail(bp.id);
          $('import-nix-source').value = detail.nixSource || '';
          await previewImportNix();
        } catch (err) {
          toast(`读取 Nix 失败：${err.message}`, 'error');
        }
      };
      item.querySelector('[data-act="customize"]').onclick = () => openCustomizeDrawer(bp);
      item.querySelector('[data-act="delete"]').onclick = async () => {
        if (!confirm(`确定从后端删除蓝图「${bp.name}」(#${bp.id})？`)) return;
        try {
          await client.deleteBlueprint(bp);
          toast(`已删除 ${bp.name}`, 'success');
          await refreshAll();
        } catch (err) {
          toast(`删除失败：${err.message}`, 'error');
        }
      };
      list.append(item);
    }
  }

  async function previewImportNix() {
    const box = $('import-preview-box');
    const nixSource = $('import-nix-source').value;
    if (!nixSource.trim()) {
      box.hidden = false;
      box.innerHTML = `<span style="color:var(--danger)">请先输入或选择 agent.nix 内容</span>`;
      return null;
    }
    try {
      const preview = await client.previewBlueprintPackage({
        files: { 'agent.nix': nixSource, ...ui.importExtraFiles },
      });
      const b = preview.build || {};
      box.hidden = false;
      box.innerHTML = `
        <div><strong>后端解析成功：</strong>${esc(b.metadata?.displayName || b.metadata?.name)} (<code>${esc(b.metadata?.name)}</code> · v${esc(b.metadata?.version || '—')})</div>
        <div><strong>引擎：</strong><code>${esc(b.engine?.executable || '—')}</code></div>
        <div><strong>软件：</strong>${esc((b.software || []).join(', ') || '无')}</div>
        <div><strong>技能：</strong>${esc((b.skills || []).map((s) => s.name).join(', ') || '无')}</div>
      `;
      return preview;
    } catch (err) {
      box.hidden = false;
      box.innerHTML = `<span style="color:var(--danger)"><strong>后端解析失败：</strong>${esc(err.message)}</span>`;
      return null;
    }
  }

  /* ==================== TASKS VIEW ==================== */
  function renderTasksView() {
    const body = $('tasks-table-body');
    const filter = $('task-state-filter')?.value || '';
    const rows = filter ? ui.cache.tasks.filter((t) => t.state === filter) : ui.cache.tasks;
    body.innerHTML = '';
    if (!rows.length) {
      body.innerHTML = `<tr><td colspan="6" class="empty-state">后端暂无任务记录</td></tr>`;
      return;
    }
    for (const t of rows) {
      const inst = ui.cache.installations.find((i) => i.installationId === t.installationId);
      const tr = document.createElement('tr');
      tr.innerHTML = `
        <td><strong>${esc(t.title)}</strong><div style="font-size:11.5px;color:var(--text-muted)">${esc(t.taskId)}</div></td>
        <td>${esc(inst?.displayName || t.installationId)}</td>
        <td><span class="status-pill ${esc(t.state)}">${esc(t.state)}</span></td>
        <td>${t.attempts}/${t.maxAttempts} · <span class="tag">${esc(t.acceptance)}</span></td>
        <td>${formatTime(t.updatedAt)}</td>
        <td class="text-right">
          <div class="actions right">
            ${t.currentRunId && client.isAdmin() ? `<button class="btn ghost small" data-act="open-dbg" type="button">调试</button>` : ''}
            ${t.state === 'delivered' && t.acceptance === 'pending' ? `<button class="btn secondary small" data-act="accept" type="button">验收通过</button>` : ''}
            ${['failed', 'interrupted'].includes(t.state) ? `<button class="btn secondary small" data-act="retry" type="button">重试</button>` : ''}
            ${['queued', 'running', 'blocked'].includes(t.state) ? `<button class="btn danger small" data-act="cancel" type="button">取消</button>` : ''}
          </div>
        </td>
      `;
      tr.querySelector('[data-act="open-dbg"]')?.addEventListener('click', async () => {
        ui.activeRunId = t.currentRunId;
        await loadActiveRunDetails();
        switchView('debug');
      });
      tr.querySelector('[data-act="accept"]')?.addEventListener('click', async () => {
        try {
          await client.acceptTask(t.taskId, 'accepted');
          toast('已验收通过', 'success');
          await refreshAll();
        } catch (err) { toast(err.message, 'error'); }
      });
      tr.querySelector('[data-act="retry"]')?.addEventListener('click', async () => {
        try {
          const updated = await client.retryTask(t.taskId);
          if (updated?.currentRunId) ui.activeRunId = updated.currentRunId;
          toast('任务已重新入队', 'success');
          await refreshAll();
        } catch (err) { toast(err.message, 'error'); }
      });
      tr.querySelector('[data-act="cancel"]')?.addEventListener('click', async () => {
        try {
          await client.cancelTask(t.taskId);
          toast('任务已取消');
          await refreshAll();
        } catch (err) { toast(err.message, 'error'); }
      });
      body.append(tr);
    }
  }

  /* ==================== DEBUG PANEL (ADMIN ONLY) ==================== */
  function renderDebugView() {
    if (!client.isAdmin()) return;

    const sel = $('dbg-blueprint-select');
    const prevVal = sel.value;
    sel.innerHTML = ui.cache.blueprints.map((bp) => `<option value="${esc(bp.blueprintKey)}">${esc(bp.name)} (${esc(bp.blueprintKey)})</option>`).join('');
    if (prevVal && ui.cache.blueprints.some((b) => b.blueprintKey === prevVal)) sel.value = prevVal;

    const runList = $('dbg-run-list');
    $('dbg-run-count').textContent = String(ui.cache.runs.length);
    runList.innerHTML = '';
    if (!ui.cache.runs.length) {
      runList.innerHTML = `<div class="empty-state">后端暂无 Run 记录</div>`;
    } else {
      for (const r of ui.cache.runs) {
        const inst = ui.cache.installations.find((i) => i.installationId === r.installationId);
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = `run-item ${r.runId === ui.activeRunId ? 'active' : ''}`;
        btn.innerHTML = `
          <div class="run-item-top">
            <strong>${esc(inst?.displayName || r.installationId)}</strong>
            <span class="status-pill ${esc(r.outcome || r.phase)}">${esc(r.outcome || r.phase)}</span>
          </div>
          <small>${esc(r.containerName || r.instanceId)}</small>
          <small>${esc(r.runId)} · gen ${r.generation}</small>
        `;
        btn.onclick = async () => {
          ui.activeRunId = r.runId;
          await loadActiveRunDetails();
          renderDebugView();
        };
        runList.append(btn);
      }
    }

    const activeRun = ui.cache.runs.find((r) => r.runId === ui.activeRunId) || null;
    renderDebugChat(activeRun);
    renderDebugInspector(activeRun);
  }

  function renderDebugChat(run) {
    const msgsBox = $('dbg-chat-messages');
    if (!run) {
      $('dbg-active-title').textContent = '尚未选择 Run';
      $('dbg-active-phase').textContent = '—';
      $('dbg-active-phase').className = 'status-pill muted';
      $('dbg-active-meta').textContent = '在左侧选择 Run 以查看事件与结果';
      $('dbg-cancel-run-btn').disabled = true;
      return;
    }

    const ended = run.phase === 'ended';
    $('dbg-active-title').textContent = run.instanceId;
    const pill = $('dbg-active-phase');
    pill.textContent = run.outcome || run.phase;
    pill.className = `status-pill ${run.outcome || run.phase}`;
    $('dbg-active-meta').textContent = `container: ${run.containerName || '—'} · cidr: ${run.assignedCidr || '—'} · rev: ${run.revisionId}`;
    $('dbg-cancel-run-btn').disabled = ended;

    msgsBox.innerHTML = '';
    const events = ui.cache.activeEvents || [];
    if (!events.length && !ui.cache.activeResult) {
      msgsBox.innerHTML = `<div class="chat-empty"><div class="chat-empty-icon">⌨️</div><h3>暂无事件或结果</h3><p>此 Run 尚未产生事件。可在下方输入目标派发新任务。</p></div>`;
      return;
    }

    for (const ev of events) {
      const div = document.createElement('div');
      div.className = 'msg system';
      div.innerHTML = `<div class="msg-bubble"><strong>#${ev.seq} ${esc(ev.type)}</strong> · ${formatTime(ev.createdAt)}</div>`;
      msgsBox.append(div);
    }

    if (ui.cache.activeResult) {
      const res = ui.cache.activeResult;
      const div = document.createElement('div');
      div.className = 'msg agent';
      div.innerHTML = `
        <div class="msg-meta">Run 结果 (${esc(res.completion)}) · ${formatTime(res.createdAt)}</div>
        <div class="msg-bubble">${esc(res.summary)}</div>
      `;
      msgsBox.append(div);
    }
    msgsBox.scrollTop = msgsBox.scrollHeight;
  }

  function renderDebugInspector(run) {
    const swTab = $('dbg-tab-software');
    const evTab = $('dbg-tab-events');
    const jsonTab = $('dbg-tab-json');

    if (!run) {
      swTab.innerHTML = `<div class="empty-state">选择 Run 后显示详情</div>`;
      evTab.innerHTML = `<div class="empty-state">暂无事件</div>`;
      jsonTab.innerHTML = `<div class="empty-state">暂无 Run 数据</div>`;
      return;
    }

    swTab.innerHTML = `
      <div class="sw-block">
        <h4>Admin RunView</h4>
        <div class="sw-kv"><span>runId</span><code>${esc(run.runId)}</code></div>
        <div class="sw-kv"><span>taskId</span><code>${esc(run.taskId || '—')}</code></div>
        <div class="sw-kv"><span>installationId</span><code>${esc(run.installationId)}</code></div>
        <div class="sw-kv"><span>instanceId</span><code>${esc(run.instanceId)}</code></div>
        <div class="sw-kv"><span>containerName</span><code>${esc(run.containerName || '—')}</code></div>
        <div class="sw-kv"><span>assignedCidr</span><code>${esc(run.assignedCidr || '—')}</code></div>
        <div class="sw-kv"><span>failureCode</span><code>${esc(run.failureCode || '—')}</code></div>
      </div>
    `;

    const events = ui.cache.activeEvents || [];
    evTab.innerHTML = events.length
      ? events.slice().reverse().map((ev) => `
          <div class="event-item">
            <div class="event-head"><code>#${ev.seq} ${esc(ev.type)}</code><span style="color:var(--text-muted);font-size:11px">${formatTime(ev.createdAt)}</span></div>
            <pre>${esc(JSON.stringify(ev.payload, null, 2))}</pre>
          </div>
        `).join('')
      : `<div class="empty-state">暂无事件</div>`;

    jsonTab.innerHTML = `<pre class="code-block">${esc(JSON.stringify(run, null, 2))}</pre>`;
  }

  /* ==================== AUDIT VIEW ==================== */
  function renderAuditView() {
    if (!client.isAdmin()) return;
    const instBox = $('admin-instances-list');
    instBox.innerHTML = ui.cache.adminInstances.length
      ? ui.cache.adminInstances.map((i) => `
          <div class="bp-item">
            <div class="bp-item-top">
              <div><strong>${esc(i.containerName || i.instanceId)}</strong><small>${esc(i.instanceId)} · ${esc(i.installationId)}</small></div>
              <span class="status-pill ${esc(String(i.state).split(' ')[0])}">${esc(i.state)}</span>
            </div>
            <small style="color:var(--text-muted)">CIDR: ${esc(i.assignedCidr || '—')}</small>
          </div>
        `).join('')
      : `<div class="empty-state">暂无实例</div>`;

    const audBox = $('admin-audit-list');
    audBox.innerHTML = ui.cache.auditLog.length
      ? ui.cache.auditLog.map((a) => `
          <div class="audit-item">
            <strong>${esc(a.action)} → <code>${esc(a.targetType)}:${esc(a.targetId)}</code></strong>
            <small>${esc(a.actorId)} · ${esc(a.outcome)} · ${formatTime(a.occurredAt)}</small>
          </div>
        `).join('')
      : `<div class="empty-state">暂无审计记录</div>`;
  }

  /* ==================== MODAL: SETTINGS ==================== */
  function openSettingsModal() {
    $('cfg-base-url').value = client.config.baseUrl || '';
    $('cfg-token').value = client.config.token || '';
    $('settings-backdrop').hidden = false;
    $('settings-modal').hidden = false;
  }

  function closeSettingsModal() {
    $('settings-backdrop').hidden = true;
    $('settings-modal').hidden = true;
  }

  /* ==================== EVENT BINDINGS ==================== */
  function bindEvents() {
    document.querySelectorAll('.nav-item[data-view]').forEach((btn) => {
      btn.onclick = () => switchView(btn.dataset.view);
    });
    $('mobile-menu-btn').onclick = () => document.querySelector('.sidebar').classList.toggle('open');

    $('quick-import-btn').onclick = () => switchView('agents');
    $('ws-import-nix-btn').onclick = () => switchView('agents');
    $('quick-debug-btn').onclick = () => switchView('debug');
    $('api-mode-btn').onclick = openSettingsModal;
    $('user-card-btn').onclick = openSettingsModal;
    $('open-conn-btn').onclick = openSettingsModal;
    $('retry-connect-btn').onclick = refreshAll;
    $('ws-refresh-btn').onclick = refreshAll;

    $('ws-agent-search').oninput = renderWorkspaceAgents;
    $('ws-new-project-btn').onclick = async () => {
      const name = prompt('输入新项目名称：');
      if (!name?.trim()) return;
      try {
        const p = await client.createProject(name.trim());
        ui.selectedProjectId = p.projectId;
        toast(`已创建项目「${p.name}」`, 'success');
        await refreshAll();
      } catch (err) {
        toast(`创建项目失败：${err.message}`, 'error');
      }
    };

    // Customize drawer
    $('cust-close-btn').onclick = closeCustomizeDrawer;
    $('customize-backdrop').onclick = closeCustomizeDrawer;
    $('cust-add-env-btn').onclick = () => addEnvRow($('cust-env-rows'));
    ['cust-display-name', 'cust-model', 'cust-source', 'cust-idle', 'cust-destroy'].forEach((id) => {
      $(id).addEventListener('input', updateCustPreview);
      $(id).addEventListener('change', updateCustPreview);
    });
    $('cust-save-only-btn').onclick = () => saveCustomized('save-only');
    $('cust-launch-debug-btn').onclick = () => saveCustomized('debug');
    $('cust-form').onsubmit = (e) => { e.preventDefault(); saveCustomized('launch'); };

    // Importer
    $('import-parse-btn').onclick = previewImportNix;
    $('import-submit-btn').onclick = async () => {
      const nixSource = $('import-nix-source').value;
      if (!nixSource.trim()) { toast('请输入 agent.nix 内容', 'error'); return; }
      try {
        const created = await client.importBlueprint({
          nixSource,
          extraFiles: ui.importExtraFiles,
        });
        ui.importExtraFiles = {};
        $('import-extra-files').textContent = '';
        toast(`已导入蓝图 #${created.id} (${created.name})`, 'success');
        await refreshAll();
      } catch (err) {
        toast(`导入失败：${err.message}`, 'error');
      }
    };

    const loadFileObj = async (file) => {
      const text = await file.text();
      if (file.name.endsWith('.json')) {
        const pkg = JSON.parse(text);
        if (typeof pkg?.files?.['agent.nix'] !== 'string') throw new Error('JSON 包缺少 files["agent.nix"]');
        $('import-nix-source').value = pkg.files['agent.nix'];
        ui.importExtraFiles = { ...pkg.files };
        delete ui.importExtraFiles['agent.nix'];
        $('import-extra-files').textContent = `附带文件：${Object.keys(ui.importExtraFiles).join('、') || '无'}`;
      } else {
        $('import-nix-source').value = text;
        ui.importExtraFiles = {};
        $('import-extra-files').textContent = `已读取：${file.name}`;
      }
      await previewImportNix();
    };

    $('import-nix-file').onchange = async (e) => {
      const f = e.target.files?.[0];
      if (!f) return;
      try { await loadFileObj(f); } catch (err) { toast(err.message, 'error'); }
      e.target.value = '';
    };

    $('import-nix-dir').onchange = async (e) => {
      const files = Array.from(e.target.files || []);
      const extra = {};
      let nix = '';
      for (const f of files) {
        const rel = f.webkitRelativePath.split('/').slice(1).join('/');
        if (rel === 'agent.nix' || rel.endsWith('/agent.nix')) nix = await f.text();
        else if (!rel.startsWith('.')) extra[rel] = await f.text();
      }
      e.target.value = '';
      if (!nix) { toast('所选目录中未找到 agent.nix', 'error'); return; }
      $('import-nix-source').value = nix;
      ui.importExtraFiles = extra;
      $('import-extra-files').textContent = `目录共读取 ${Object.keys(extra).length + 1} 个文件`;
      await previewImportNix();
    };

    const dz = $('nix-dropzone');
    dz.addEventListener('dragover', (e) => { e.preventDefault(); dz.classList.add('dragover'); });
    dz.addEventListener('dragleave', () => dz.classList.remove('dragover'));
    dz.addEventListener('drop', async (e) => {
      e.preventDefault();
      dz.classList.remove('dragover');
      const f = e.dataTransfer?.files?.[0];
      if (f) {
        try { await loadFileObj(f); } catch (err) { toast(err.message, 'error'); }
      }
    });

    $('task-state-filter').onchange = refreshAll;
    $('refresh-tasks-btn').onclick = refreshAll;
    $('refresh-audit-btn').onclick = refreshAll;
    $('dbg-refresh-run-btn').onclick = refreshAll;

    // Debug panel
    $('debug-launch-form').onsubmit = async (e) => {
      e.preventDefault();
      const key = $('dbg-blueprint-select').value;
      const bp = ui.cache.blueprints.find((b) => b.blueprintKey === key);
      if (!bp) { toast('请先导入蓝图', 'error'); return; }
      if (ui.selectedProjectId == null) { toast('请先在 Workspace 创建一个项目', 'error'); return; }

      const environment = {};
      for (const line of $('dbg-env').value.split('\n')) {
        const idx = line.indexOf('=');
        if (idx > 0) environment[line.slice(0, idx).trim()] = line.slice(idx + 1);
      }

      try {
        const inst = await client.createInstallation({
          blueprintKey: bp.blueprintKey,
          displayName: `${bp.name} · 调试`,
          revisionId: bp.latestRevisionId,
          overrides: {
            model: $('dbg-model').value.trim() || null,
            environment,
          },
        });
        const task = await client.createTask({
          projectId: ui.selectedProjectId,
          installationId: inst.installationId,
          title: `[DEBUG] ${bp.name}`,
          goal: $('dbg-goal').value.trim(),
          maxDurationSeconds: Number($('dbg-ttl').value || 900),
        });
        if (task.currentRunId) ui.activeRunId = task.currentRunId;
        toast(`已创建任务 ${task.taskId}（${task.state}）`, 'success');
        await refreshAll();
      } catch (err) {
        toast(`操作失败：${err.message}`, 'error');
      }
    };

    const sendDebugTask = async (text) => {
      if (!text.trim()) return;
      const run = ui.cache.runs.find((r) => r.runId === ui.activeRunId);
      const installationId = run?.installationId || ui.cache.installations[0]?.installationId;
      if (!installationId) { toast('请先安装或选择一个实例', 'error'); return; }
      if (ui.selectedProjectId == null) { toast('请先创建一个项目', 'error'); return; }
      try {
        const task = await client.createTask({
          projectId: ui.selectedProjectId,
          installationId,
          title: text.trim().slice(0, 40),
          goal: text.trim(),
        });
        $('dbg-chat-input').value = '';
        if (task.currentRunId) ui.activeRunId = task.currentRunId;
        toast(`已派发任务 ${task.taskId}`, 'success');
        await refreshAll();
      } catch (err) {
        toast(`派发失败：${err.message}`, 'error');
      }
    };

    $('dbg-chat-form').onsubmit = (e) => { e.preventDefault(); sendDebugTask($('dbg-chat-input').value); };
    $('dbg-chat-input').addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && !e.shiftKey) {
        e.preventDefault();
        sendDebugTask($('dbg-chat-input').value);
      }
    });
    $('dbg-cancel-run-btn').onclick = async () => {
      if (!ui.activeRunId) return;
      try {
        await client.adminCancelRun(ui.activeRunId);
        toast('已请求取消 Run');
        await refreshAll();
      } catch (err) { toast(err.message, 'error'); }
    };

    document.querySelectorAll('.tab-btn[data-dbg-tab]').forEach((btn) => {
      btn.onclick = () => {
        ui.activeDbgTab = btn.dataset.dbgTab;
        document.querySelectorAll('.tab-btn[data-dbg-tab]').forEach((b) => b.classList.toggle('active', b === btn));
        document.querySelectorAll('.tab-panel').forEach((p) => p.classList.toggle('active', p.id === `dbg-tab-${ui.activeDbgTab}`));
      };
    });

    // Settings modal
    $('settings-close-btn').onclick = closeSettingsModal;
    $('cfg-cancel-btn').onclick = closeSettingsModal;
    $('settings-backdrop').onclick = closeSettingsModal;
    $('settings-form').onsubmit = async (e) => {
      e.preventDefault();
      client.updateConfig({
        baseUrl: $('cfg-base-url').value,
        token: $('cfg-token').value,
      });
      closeSettingsModal();
      await refreshAll();
    };
  }

  bindEvents();
  refreshAll();
})();
