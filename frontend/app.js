(function () {
  'use strict';

  const client = new AgentclusterClient();
  const $ = (id) => document.getElementById(id);
  const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

  const ui = {
    view: 'workspace',
    cwd: '/workspace',
    selectedFile: '/workspace/README.md',
    selectedProjectId: 1,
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
      tasks: [],
      runs: [],
      auditLog: [],
      adminInstances: [],
    },
  };

  function toast(message, kind = '') {
    const stack = $('toast-stack');
    const el = document.createElement('div');
    el.className = `toast ${kind}`;
    el.textContent = message;
    stack.append(el);
    setTimeout(() => el.remove(), 3200);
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

  function renderRichText(text) {
    const parts = String(text || '').split(/```([a-zA-Z0-9_-]*)\n([\s\S]*?)```/g);
    let html = '';
    for (let i = 0; i < parts.length; i += 3) {
      let prose = esc(parts[i] || '');
      prose = prose.replace(/\*\*([^*]+)\*\*/g, '<strong>$1</strong>');
      prose = prose.replace(/`([^`]+)`/g, '<code>$1</code>');
      html += prose;
      if (parts[i + 2] !== undefined) {
        html += `<pre><code>${esc(parts[i + 2])}</code></pre>`;
      }
    }
    return html;
  }

  const VIEW_META = {
    workspace: ['Workspace 工作区', '浏览 /workspace 目录内容，选择已导入的 Agent 并个性化配置后实例化'],
    agents: ['Agent 列表与导入', '导入 agent.nix 内容到 Agent 列表，并管理所有可用蓝图'],
    tasks: ['任务与运行', '查看异步任务队列、重试/取消/验收，并可跳转调试台'],
    debug: ['调试面板（管理员专用）', '手动实例化 Agent，在实例中交互对话并 debug 软件环境'],
    audit: ['审计与实例', '管理员查看所有用户实例与平台审计日志'],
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

  async function refreshAll() {
    try {
      const [me, resources, network, usage, projects, blueprints, installations, tasksPage, runs] = await Promise.all([
        client.getMe(),
        client.getResources(),
        client.getNetwork(),
        client.getUsageSummary(),
        client.listProjects(),
        client.listBlueprints(),
        client.listInstallations(),
        client.listTasks($('task-state-filter')?.value || ''),
        client.adminListRuns(),
      ]);
      ui.cache.me = me;
      ui.cache.resources = resources;
      ui.cache.network = network;
      ui.cache.usage = usage;
      ui.cache.projects = projects || [];
      ui.cache.blueprints = blueprints || [];
      ui.cache.installations = installations || [];
      ui.cache.tasks = tasksPage?.items || [];
      ui.cache.runs = runs || [];

      if (client.isAdmin()) {
        const [auditLog, adminInstances] = await Promise.all([
          client.adminAuditLog(),
          client.adminListUserInstances(),
        ]);
        ui.cache.auditLog = auditLog || [];
        ui.cache.adminInstances = adminInstances || [];
      }

      if (!ui.activeRunId && ui.cache.runs.length) {
        const live = ui.cache.runs.find((r) => r.phase !== 'ended');
        ui.activeRunId = (live || ui.cache.runs[0]).runId;
      }
      if (!ui.cache.projects.some((p) => p.projectId === ui.selectedProjectId) && ui.cache.projects.length) {
        ui.selectedProjectId = ui.cache.projects[0].projectId;
      }

      renderChrome();
      renderCurrentView();
    } catch (err) {
      toast(`数据刷新失败：${err.message}`, 'error');
    }
  }

  function renderChrome() {
    const me = ui.cache.me;
    const isAdmin = (me?.platformRoles || []).includes('admin');
    const rolesText = (me?.platformRoles || []).join(' · ') || 'user';

    $('user-display-name').textContent = me?.displayName || '默认管理员';
    $('user-roles-text').textContent = rolesText;
    $('user-avatar').textContent = isAdmin ? 'AD' : 'US';
    $('ws-user-handle').textContent = me?.handle || 'admin';
    $('ws-user-roles').textContent = `权限：${(me?.platformRoles || []).join(', ')}（免登录默认）`;

    const modeBadge = $('api-mode-btn');
    const live = client.isLive();
    modeBadge.classList.toggle('live', live);
    $('api-mode-text').textContent = live ? '已连接后端 · Live API' : '本地模拟 · OpenAPI v1';

    $('nav-agent-count').textContent = String(ui.cache.blueprints.length);
    $('nav-task-count').textContent = String(ui.cache.tasks.length);
    const activeRunsCount = ui.cache.runs.filter((r) => r.phase !== 'ended').length;
    $('nav-live-dot').hidden = activeRunsCount === 0;

    // Quota sidebar
    const res = ui.cache.resources;
    if (res?.quota) {
      const q = res.quota;
      $('quota-cidr').textContent = ui.cache.network?.cidr || '—';
      const instPct = Math.min(100, (res.allocatedInstances / Math.max(1, q.maxInstances)) * 100);
      const cpuPct = Math.min(100, (res.allocatedCpuPercent / Math.max(1, q.maxCpuPercent)) * 100);
      const memPct = Math.min(100, (res.allocatedMemoryBytes / Math.max(1, q.maxMemoryBytes)) * 100);
      $('quota-inst-bar').style.width = `${instPct}%`;
      $('quota-cpu-bar').style.width = `${cpuPct}%`;
      $('quota-mem-bar').style.width = `${memPct}%`;
      $('quota-inst-text').textContent = `${res.allocatedInstances} / ${q.maxInstances}`;
      $('quota-cpu-text').textContent = `${res.allocatedCpuPercent}% / ${q.maxCpuPercent}%`;
      $('quota-mem-text').textContent = `${formatBytes(res.allocatedMemoryBytes)} / ${formatBytes(q.maxMemoryBytes)}`;
    }

    // Admin lock banners
    $('debug-lock-banner').hidden = isAdmin;
    $('debug-workspace').hidden = !isAdmin;
    $('audit-lock-banner').hidden = isAdmin;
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
    const files = client.listWorkspaceFiles();
    const usage = ui.cache.usage || {};
    $('ws-file-count').textContent = String(files.filter((f) => f.type === 'file').length);
    $('ws-blueprint-count').textContent = String(ui.cache.blueprints.length);
    $('ws-installed-count').textContent = `已个性化配置 ${ui.cache.installations.length} 个`;
    const totalTokens = (usage.inputTokensKnown || 0) + (usage.outputTokensKnown || 0);
    $('ws-token-count').textContent = totalTokens.toLocaleString('zh-CN');
    $('ws-req-count').textContent = `请求 ${usage.requestCount || 0} 次`;

    renderBreadcrumbs();
    renderFileExplorer(files);
    renderProjects();
    renderMiniInstallations();
    renderWorkspaceAgents();
  }

  function renderBreadcrumbs() {
    const box = $('ws-breadcrumbs');
    const segments = ui.cwd.split('/').filter(Boolean);
    box.innerHTML = '';
    let acc = '';
    segments.forEach((seg, idx) => {
      acc += '/' + seg;
      const target = acc;
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = `crumb ${idx === segments.length - 1 ? 'current' : ''}`;
      btn.textContent = seg;
      if (idx < segments.length - 1) {
        btn.onclick = () => { ui.cwd = target; renderWorkspace(); };
      }
      box.append(btn);
      if (idx < segments.length - 1) {
        const sep = document.createElement('span');
        sep.textContent = '/';
        box.append(sep);
      }
    });
  }

  function renderFileExplorer(allFiles) {
    const list = $('ws-file-list');
    list.innerHTML = '';
    const prefix = ui.cwd.endsWith('/') ? ui.cwd : `${ui.cwd}/`;

    if (ui.cwd !== '/workspace') {
      const parent = ui.cwd.slice(0, ui.cwd.lastIndexOf('/')) || '/workspace';
      const up = document.createElement('button');
      up.type = 'button';
      up.className = 'file-row';
      up.innerHTML = `<span class="file-icon">↩</span><span class="file-name">..（返回上一级）</span>`;
      up.onclick = () => { ui.cwd = parent; renderWorkspace(); };
      list.append(up);
    }

    const children = allFiles.filter((f) => {
      if (!f.path.startsWith(prefix)) return false;
      const rest = f.path.slice(prefix.length);
      return rest && !rest.includes('/');
    });

    if (!children.length) {
      const empty = document.createElement('div');
      empty.className = 'empty-state';
      empty.textContent = '此目录为空';
      list.append(empty);
    } else {
      for (const entry of children) {
        const name = entry.path.slice(prefix.length);
        const row = document.createElement('button');
        row.type = 'button';
        row.className = `file-row ${ui.selectedFile === entry.path ? 'active' : ''}`;
        const icon = entry.type === 'dir' ? '📁' : name.endsWith('.nix') ? '❄️' : name.endsWith('.json') ? '🧾' : '📄';
        const meta = entry.type === 'dir' ? '目录' : `${(entry.content || '').length} B`;
        row.innerHTML = `<span class="file-icon">${icon}</span><span class="file-name">${esc(name)}</span><span class="file-meta">${meta}</span>`;
        row.onclick = () => {
          if (entry.type === 'dir') {
            ui.cwd = entry.path;
            ui.selectedFile = null;
          } else {
            ui.selectedFile = entry.path;
          }
          renderWorkspace();
        };
        list.append(row);
      }
    }

    const preview = $('ws-file-preview');
    const selected = allFiles.find((f) => f.path === ui.selectedFile && f.type === 'file');
    if (!selected) {
      preview.innerHTML = `<div class="file-preview-empty">选择左侧文件以查看或编辑内容${ui.cwd !== '/workspace' ? '' : '<br><small>支持上传或编辑 .nix 文件后直接导入 Agent 列表</small>'}</div>`;
      return;
    }

    const isNix = selected.path.endsWith('.nix');
    preview.innerHTML = `
      <div class="file-preview-head">
        <strong title="${esc(selected.path)}">${esc(selected.path)}</strong>
        <div class="actions">
          ${isNix ? `<button class="btn secondary small" id="ws-import-this-nix" type="button">导入为 Agent</button>` : ''}
          <button class="btn ghost small" id="ws-save-file-btn" type="button">保存</button>
          <button class="btn danger ghost small" id="ws-del-file-btn" type="button">删除</button>
        </div>
      </div>
      <textarea class="file-preview-editor" id="ws-file-editor" spellcheck="false"></textarea>
    `;
    const editor = $('ws-file-editor');
    editor.value = selected.content || '';
    $('ws-save-file-btn').onclick = () => {
      client.upsertWorkspaceFile(selected.path, editor.value);
      toast(`已保存 ${selected.path}`, 'success');
      renderWorkspace();
    };
    $('ws-del-file-btn').onclick = () => {
      if (!confirm(`确定删除 ${selected.path}？`)) return;
      client.deleteWorkspaceEntry(selected.path);
      ui.selectedFile = null;
      toast('已删除文件');
      renderWorkspace();
    };
    if (isNix) {
      $('ws-import-this-nix').onclick = async () => {
        try {
          const parsed = NixParser.parseAgentNix(editor.value);
          const bp = await client.importBlueprint({ parsed });
          toast(`已导入 Agent「${bp.name}」到列表`, 'success');
          await refreshAll();
        } catch (err) {
          toast(`解析失败：${err.message}`, 'error');
        }
      };
    }
  }

  function renderProjects() {
    const box = $('ws-project-list');
    box.innerHTML = '';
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
      box.innerHTML = `<div class="empty-state">尚未保存个性化配置</div>`;
      return;
    }
    for (const inst of ui.cache.installations.slice(0, 4)) {
      const el = document.createElement('div');
      el.className = 'mini-inst';
      el.innerHTML = `
        <div style="min-width:0">
          <strong>${esc(inst.displayName)}</strong>
          <small>${esc(inst.blueprintKey)} · rev ${inst.configRevision}${inst.overrides?.model ? ` · ${esc(inst.overrides.model)}` : ''}</small>
        </div>
        <button class="btn secondary small" type="button">启动</button>
      `;
      el.querySelector('button').onclick = async () => {
        const res = await client.createTaskAndRun({
          projectId: ui.selectedProjectId,
          installationId: inst.installationId,
          title: `${inst.displayName} · 快速运行`,
          goal: '从 Workspace 快速实例化启动',
          isDebug: true,
        });
        ui.activeRunId = res.run?.runId || ui.activeRunId;
        toast(`已启动实例 ${res.run?.containerName || ''}`, 'success');
        await refreshAll();
        if (client.isAdmin()) switchView('debug');
      };
      box.append(el);
    }
  }

  function renderWorkspaceAgents() {
    const grid = $('ws-agent-grid');
    const q = ($('ws-agent-search')?.value || '').trim().toLowerCase();
    const list = ui.cache.blueprints.filter((bp) => {
      if (!q) return true;
      const hay = `${bp.name} ${bp.blueprintKey} ${bp.parsed?.metadata?.description || ''} ${(bp.parsed?.software || []).join(' ')}`.toLowerCase();
      return hay.includes(q);
    });
    grid.innerHTML = '';
    if (!list.length) {
      grid.innerHTML = `<div class="empty-state">没有匹配的 Agent，请先导入 agent.nix</div>`;
      return;
    }
    for (const bp of list) {
      const parsed = bp.parsed || {};
      const sw = parsed.software || [];
      const skills = parsed.skills || [];
      const card = document.createElement('article');
      card.className = 'agent-card';
      const iconCls = bp.blueprintKey.includes('douyin') ? 'douyin' : bp.blueprintKey.includes('codex') ? 'codex' : '';
      const initial = (bp.name || bp.blueprintKey || 'A').slice(0, 1).toUpperCase();
      card.innerHTML = `
        <div class="agent-card-top">
          <div class="agent-icon ${iconCls}">${esc(initial)}</div>
          <div class="agent-card-title">
            <h3>${esc(bp.name)}</h3>
            <small>${esc(bp.blueprintKey)} · v${esc(parsed.metadata?.version || '1.0.0')}</small>
          </div>
          <span class="tag blue">${esc(parsed.engine?.type || 'codex')}</span>
        </div>
        <p class="agent-desc">${esc(parsed.metadata?.description || '通过 agent.nix 导入的 Agent')}</p>
        <div class="tag-row">
          ${sw.slice(0, 5).map((s) => `<span class="tag">${esc(s)}</span>`).join('')}
          ${skills.map((sk) => `<span class="tag purple">skill:${esc(sk.name)}</span>`).join('')}
          <span class="tag green">${esc(parsed.network?.mode || 'bridge')}</span>
        </div>
        <div class="agent-card-foot">
          <button class="btn ghost small" data-action="debug" type="button">调试台打开</button>
          <button class="btn primary small" data-action="customize" type="button">个性化并实例化</button>
        </div>
      `;
      card.querySelector('[data-action="customize"]').onclick = () => openCustomizeDrawer(bp);
      card.querySelector('[data-action="debug"]').onclick = () => {
        if (!client.isAdmin()) {
          toast('调试面板仅限管理员访问', 'error');
          return;
        }
        switchView('debug');
        $('dbg-blueprint-select').value = bp.blueprintKey;
      };
      grid.append(card);
    }
  }

  /* ==================== CUSTOMIZE DRAWER ==================== */
  function openCustomizeDrawer(bp) {
    ui.customizingBlueprint = bp;
    const parsed = bp.parsed || {};
    $('cust-title').textContent = bp.name;
    $('cust-subtitle').textContent = `${bp.blueprintKey} · rev ${bp.latestRevisionId || 1} · engine: ${parsed.engine?.executable || 'codex'}`;
    $('cust-summary-strip').innerHTML = `
      <span><strong>软件：</strong>${esc((parsed.software || []).join(', ') || '默认')}</span>
      <span><strong>技能：</strong>${esc((parsed.skills || []).map((s) => s.name).join(', ') || '无')}</span>
      <span><strong>网络：</strong>${esc(parsed.network?.mode || 'bridge')}</span>
    `;
    $('cust-display-name').value = `${bp.name} · 自定义`;
    $('cust-project').innerHTML = ui.cache.projects.map((p) => `<option value="${p.projectId}" ${p.projectId === ui.selectedProjectId ? 'selected' : ''}>${esc(p.name)}</option>`).join('');
    $('cust-model').value = parsed.llm?.model || '';
    $('cust-source').value = parsed.llm?.sourceRef || '';
    $('cust-idle').value = parsed.instancePolicy?.idleTimeoutSeconds ?? 300;
    $('cust-destroy').value = String(parsed.instancePolicy?.destroyOnIdle ?? true);
    $('cust-goal').value = '';

    const envBox = $('cust-env-rows');
    envBox.innerHTML = '';
    const defaultEnv = parsed.environment || {};
    if (Object.keys(defaultEnv).length) {
      for (const [k, v] of Object.entries(defaultEnv)) addEnvRow(envBox, k, v);
    } else {
      addEnvRow(envBox, 'TZ', 'Asia/Shanghai');
    }

    const portBox = $('cust-port-rows');
    portBox.innerHTML = '';
    const ports = parsed.network?.ports || [];
    if (!ports.length) {
      portBox.innerHTML = `<div class="note-line">此蓝图未声明可覆盖的监听端口</div>`;
    } else {
      for (const p of ports) {
        const row = document.createElement('div');
        row.className = 'kv-row';
        row.innerHTML = `
          <input type="text" value="${esc(p.name)}" readonly>
          <input type="number" min="1" max="65535" data-port-name="${esc(p.name)}" placeholder="默认 ${p.container}" value="${p.container}">
          <span class="pill">${esc(p.protocol)}</span>
        `;
        row.querySelector('input[type="number"]').oninput = updateCustPreview;
        portBox.append(row);
      }
    }

    updateCustPreview();
    $('customize-backdrop').hidden = false;
    $('customize-drawer').hidden = false;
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
      if (inp.value) ports[name] = Number(inp.value);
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
    const overrides = readCustOverrides();
    const dep = client.buildDeploymentView(bp, overrides, 0);
    const payload = {
      installationRequest: {
        blueprintKey: bp.blueprintKey,
        displayName: $('cust-display-name').value.trim() || bp.name,
        revisionId: bp.latestRevisionId || 1,
      },
      settingsOverrides: overrides,
      effective: dep.effective,
    };
    $('cust-json-preview').textContent = JSON.stringify(payload, null, 2);
  }

  function closeCustomizeDrawer() {
    $('customize-backdrop').hidden = true;
    $('customize-drawer').hidden = true;
    ui.customizingBlueprint = null;
  }

  async function saveCustomized(mode) {
    const bp = ui.customizingBlueprint;
    if (!bp) return;
    const displayName = $('cust-display-name').value.trim() || bp.name;
    const projectId = Number($('cust-project').value || ui.selectedProjectId);
    const goal = $('cust-goal').value.trim() || `启动 ${displayName}`;
    const overrides = readCustOverrides();

    try {
      const inst = await client.createInstallation({ blueprintKey: bp.blueprintKey, displayName, overrides });
      if (mode === 'save-only') {
        toast(`已保存个性化配置「${inst.displayName}」`, 'success');
        closeCustomizeDrawer();
        await refreshAll();
        return;
      }
      const res = await client.createTaskAndRun({
        projectId,
        installationId: inst.installationId,
        title: `${displayName} · 实例`,
        goal,
        isDebug: mode === 'debug',
      });
      ui.activeRunId = res.run?.runId || ui.activeRunId;
      closeCustomizeDrawer();
      toast(`已实例化 ${res.run?.containerName || inst.displayName}`, 'success');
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
    for (const bp of ui.cache.blueprints) {
      const p = bp.parsed || {};
      const item = document.createElement('div');
      item.className = 'bp-item';
      item.innerHTML = `
        <div class="bp-item-top">
          <div>
            <strong>${esc(bp.name)}</strong>
            <small>${esc(bp.blueprintKey)} · rev ${bp.latestRevisionId || 1} · v${esc(p.metadata?.version || '1.0.0')}</small>
          </div>
          <span class="tag blue">${esc(p.engine?.executable || 'codex')}</span>
        </div>
        <div class="tag-row">
          ${(p.software || []).map((s) => `<span class="tag">${esc(s)}</span>`).join('')}
          ${(p.skills || []).map((s) => `<span class="tag purple">skill:${esc(s.name)}</span>`).join('')}
        </div>
        <div class="actions right">
          <button class="btn ghost small" data-act="nix" type="button">查看 Nix</button>
          <button class="btn secondary small" data-act="customize" type="button">配置并实例化</button>
          <button class="btn danger ghost small" data-act="delete" type="button">移除</button>
        </div>
      `;
      item.querySelector('[data-act="nix"]').onclick = () => {
        $('import-key').value = bp.blueprintKey;
        $('import-display-name').value = bp.name;
        $('import-nix-source').value = p.nixSource || '';
        previewImportNix();
      };
      item.querySelector('[data-act="customize"]').onclick = () => openCustomizeDrawer(bp);
      item.querySelector('[data-act="delete"]').onclick = async () => {
        if (!confirm(`确定移除 Agent「${bp.name}」？`)) return;
        try {
          await client.deleteBlueprint(bp);
          toast(`已移除 ${bp.name}`, 'success');
          await refreshAll();
        } catch (err) {
          toast(`删除失败：${err.message}`, 'error');
        }
      };
      list.append(item);
    }
  }

  function previewImportNix() {
    const box = $('import-preview-box');
    try {
      const parsed = NixParser.parseAgentNix($('import-nix-source').value);
      if (!$('import-key').value.trim()) $('import-key').value = NixParser.slugifyKey(parsed.metadata.name);
      if (!$('import-display-name').value.trim()) $('import-display-name').value = parsed.metadata.displayName;
      box.hidden = false;
      box.innerHTML = `
        <div><strong>解析成功：</strong>${esc(parsed.metadata.displayName)} (<code>${esc(parsed.metadata.name)}</code> · v${esc(parsed.metadata.version)})</div>
        <div><strong>引擎：</strong><code>${esc(parsed.engine.executable)}</code> ${esc((parsed.engine.args || []).join(' '))}</div>
        <div><strong>软件：</strong>${esc((parsed.software || []).join(', ') || '无')}</div>
        <div><strong>技能：</strong>${esc((parsed.skills || []).map((s) => s.name).join(', ') || '无')}</div>
        <div><strong>网络：</strong>${esc(parsed.network.mode)} · 端口 ${parsed.network.ports.length} 个 · 空闲回收 ${parsed.instancePolicy.idleTimeoutSeconds}s</div>
      `;
      return parsed;
    } catch (err) {
      box.hidden = false;
      box.innerHTML = `<span style="color:var(--danger)"><strong>解析失败：</strong>${esc(err.message)}</span>`;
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
      body.innerHTML = `<tr><td colspan="6" class="empty-state">暂无任务记录</td></tr>`;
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
            ${['failed', 'cancelled', 'interrupted'].includes(t.state) ? `<button class="btn secondary small" data-act="retry" type="button">重试</button>` : ''}
            ${['queued', 'running', 'blocked'].includes(t.state) ? `<button class="btn danger small" data-act="cancel" type="button">取消</button>` : ''}
          </div>
        </td>
      `;
      tr.querySelector('[data-act="open-dbg"]')?.addEventListener('click', () => {
        ui.activeRunId = t.currentRunId;
        switchView('debug');
      });
      tr.querySelector('[data-act="accept"]')?.addEventListener('click', async () => {
        await client.acceptTask(t.taskId, 'accepted');
        toast('已验收通过', 'success');
        await refreshAll();
      });
      tr.querySelector('[data-act="retry"]')?.addEventListener('click', async () => {
        const res = await client.retryTask(t.taskId);
        ui.activeRunId = res?.run?.runId || ui.activeRunId;
        toast('任务已重新派发', 'success');
        await refreshAll();
      });
      tr.querySelector('[data-act="cancel"]')?.addEventListener('click', async () => {
        await client.cancelTask(t.taskId);
        toast('任务已取消');
        await refreshAll();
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
    for (const r of ui.cache.runs) {
      const inst = ui.cache.installations.find((i) => i.installationId === r.installationId);
      const bp = inst ? ui.cache.blueprints.find((b) => b.blueprintKey === inst.blueprintKey) : null;
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = `run-item ${r.runId === ui.activeRunId ? 'active' : ''}`;
      btn.innerHTML = `
        <div class="run-item-top">
          <strong>${esc(bp?.name || inst?.blueprintKey || r.installationId)}</strong>
          <span class="status-pill ${esc(r.outcome || r.phase)}">${esc(r.outcome || r.phase)}</span>
        </div>
        <small>${esc(r.containerName || r.instanceId)}</small>
        <small>${esc(r.runId)} · gen ${r.generation}</small>
      `;
      btn.onclick = () => { ui.activeRunId = r.runId; renderDebugView(); };
      runList.append(btn);
    }

    const activeRun = ui.cache.runs.find((r) => r.runId === ui.activeRunId) || null;
    renderDebugChat(activeRun);
    renderDebugInspector(activeRun);
  }

  function renderDebugChat(run) {
    const msgsBox = $('dbg-chat-messages');
    if (!run) {
      $('dbg-active-title').textContent = '尚未选择实例';
      $('dbg-active-phase').textContent = '—';
      $('dbg-active-phase').className = 'status-pill muted';
      $('dbg-active-meta').textContent = '请在左侧手动实例化一个 Agent 或选择已有实例开始对话与调试';
      $('dbg-probe-btn').disabled = true;
      $('dbg-cancel-run-btn').disabled = true;
      $('dbg-chat-input').disabled = true;
      $('dbg-send-btn').disabled = true;
      $('dbg-composer-hint').textContent = '未连接实例';
      return;
    }

    const inst = ui.cache.installations.find((i) => i.installationId === run.installationId);
    const bp = inst ? ui.cache.blueprints.find((b) => b.blueprintKey === inst.blueprintKey) : null;
    const ended = run.phase === 'ended';

    $('dbg-active-title').textContent = bp ? `${bp.name} · ${run.instanceId}` : run.instanceId;
    const pill = $('dbg-active-phase');
    pill.textContent = run.outcome || run.phase;
    pill.className = `status-pill ${run.outcome || run.phase}`;
    $('dbg-active-meta').textContent = `container: ${run.containerName || '—'} · cidr: ${run.assignedCidr || '—'} · rev: ${run.revisionId}`;

    $('dbg-probe-btn').disabled = ended;
    $('dbg-cancel-run-btn').disabled = ended;
    $('dbg-chat-input').disabled = ended;
    $('dbg-send-btn').disabled = ended;
    $('dbg-composer-hint').textContent = ended ? '该实例已结束，请在左侧重新实例化' : `已连接到 ${run.containerName}（Enter 发送）`;

    const messages = client.getChatMessages(run.runId);
    msgsBox.innerHTML = '';
    for (const m of messages) {
      const div = document.createElement('div');
      div.className = `msg ${m.role}`;
      const label = m.role === 'user' ? '管理员' : m.role === 'agent' ? (bp?.name || 'Agent') : '';
      div.innerHTML = `
        ${label ? `<div class="msg-meta">${esc(label)} · ${formatTime(m.ts)}</div>` : ''}
        <div class="msg-bubble">${renderRichText(m.text)}</div>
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
      swTab.innerHTML = `<div class="empty-state">选择实例后显示软件与环境信息</div>`;
      evTab.innerHTML = `<div class="empty-state">暂无事件</div>`;
      jsonTab.innerHTML = `<div class="empty-state">暂无 Run 数据</div>`;
      return;
    }

    const inst = ui.cache.installations.find((i) => i.installationId === run.installationId);
    const bp = inst ? ui.cache.blueprints.find((b) => b.blueprintKey === inst.blueprintKey) : null;
    const dep = bp ? client.buildDeploymentView(bp, inst?.overrides || {}, inst?.configRevision || 1) : null;
    const parsed = bp?.parsed || {};

    swTab.innerHTML = `
      <div class="sw-block">
        <h4>引擎与运行时</h4>
        <div class="sw-kv"><span>类型</span><code>${esc(parsed.engine?.type || 'codex')}</code></div>
        <div class="sw-kv"><span>可执行</span><code>${esc(parsed.engine?.executable || 'codex')}</code></div>
        <div class="sw-kv"><span>模型</span><code>${esc(dep?.effective?.llm?.model || 'default')}</code></div>
        <div class="sw-kv"><span>容器名</span><code>${esc(run.containerName || '—')}</code></div>
        <div class="sw-kv"><span>网络</span><code>${esc(parsed.network?.mode || 'bridge')} · ${esc(run.assignedCidr || '—')}</code></div>
      </div>
      <div class="sw-block">
        <h4>声明软件 (pkgs)</h4>
        <div class="tag-row">${(parsed.software || []).length ? parsed.software.map((s) => `<span class="tag blue">${esc(s)}</span>`).join('') : '<span class="note-line">无额外软件包</span>'}</div>
      </div>
      <div class="sw-block">
        <h4>技能 (Skills)</h4>
        <div class="tag-row">${(parsed.skills || []).length ? parsed.skills.map((s) => `<span class="tag purple">${esc(s.name)}</span>`).join('') : '<span class="note-line">无绑定技能</span>'}</div>
      </div>
      <div class="sw-block">
        <h4>生效环境变量</h4>
        ${Object.entries(dep?.effective?.environment || {}).map(([k, v]) => `<div class="sw-kv"><span>${esc(k)}</span><code>${esc(v)}</code></div>`).join('') || '<span class="note-line">无</span>'}
      </div>
    `;

    const events = client.getTaskEvents(run.taskId);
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
              <span class="status-pill ${esc(i.state.split(' ')[0])}">${esc(i.state)}</span>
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
    $('cfg-mode').value = client.config.mode;
    $('cfg-base-url').value = client.config.baseUrl || '';
    $('cfg-token').value = client.config.token || '';
    $('cfg-role-mode').value = client.config.roleMode || 'admin_user';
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
    document.querySelectorAll('[data-goto]').forEach((btn) => {
      btn.onclick = () => switchView(btn.dataset.goto);
    });
    $('mobile-menu-btn').onclick = () => document.querySelector('.sidebar').classList.toggle('open');

    $('quick-import-btn').onclick = () => switchView('agents');
    $('ws-import-nix-btn').onclick = () => switchView('agents');
    $('quick-debug-btn').onclick = () => switchView('debug');
    $('api-mode-btn').onclick = openSettingsModal;
    $('user-card-btn').onclick = openSettingsModal;
    $('restore-admin-btn').onclick = async () => {
      client.updateConfig({ roleMode: 'admin_user' });
      toast('已恢复默认管理员 && 用户权限', 'success');
      await refreshAll();
    };

    // Workspace explorer actions
    $('ws-agent-search').oninput = renderWorkspaceAgents;
    $('ws-new-folder-btn').onclick = () => {
      const name = prompt('新建文件夹名称：');
      if (!name?.trim()) return;
      client.createWorkspaceFolder(`${ui.cwd}/${name.trim()}`);
      toast('已创建文件夹', 'success');
      renderWorkspace();
    };
    $('ws-new-file-btn').onclick = () => {
      const name = prompt('新建文件名（例如 agent.nix 或 notes.md）：');
      if (!name?.trim()) return;
      const path = client.upsertWorkspaceFile(`${ui.cwd}/${name.trim()}`, '');
      ui.selectedFile = path;
      renderWorkspace();
    };
    $('ws-upload-file').onchange = async (e) => {
      const files = Array.from(e.target.files || []);
      for (const f of files) {
        const text = await f.text();
        const path = client.upsertWorkspaceFile(`${ui.cwd}/${f.name}`, text);
        ui.selectedFile = path;
      }
      e.target.value = '';
      if (files.length) {
        toast(`已上传 ${files.length} 个文件到 ${ui.cwd}`, 'success');
        renderWorkspace();
      }
    };
    $('ws-new-project-btn').onclick = async () => {
      const name = prompt('输入新项目名称：');
      if (!name?.trim()) return;
      const p = await client.createProject(name.trim());
      ui.selectedProjectId = p.projectId;
      toast(`已创建项目「${p.name}」`, 'success');
      await refreshAll();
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
    $('load-sample-codex').onclick = () => {
      $('import-key').value = '';
      $('import-display-name').value = '';
      $('import-nix-source').value = NixParser.SAMPLE_CODEX_NIX;
      previewImportNix();
    };
    $('load-sample-douyin').onclick = () => {
      $('import-key').value = '';
      $('import-display-name').value = '';
      $('import-nix-source').value = NixParser.SAMPLE_DOUYIN_NIX;
      previewImportNix();
    };
    $('import-parse-btn').onclick = previewImportNix;
    $('import-submit-btn').onclick = async () => {
      const parsed = previewImportNix();
      if (!parsed) return;
      try {
        const bp = await client.importBlueprint({
          blueprintKey: $('import-key').value.trim(),
          displayName: $('import-display-name').value.trim(),
          parsed,
          extraFiles: ui.importExtraFiles,
        });
        ui.importExtraFiles = {};
        $('import-extra-files').textContent = '';
        toast(`已导入 Agent「${bp.name}」到列表`, 'success');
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
      $('import-key').value = '';
      $('import-display-name').value = '';
      previewImportNix();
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
      $('import-key').value = '';
      $('import-display-name').value = '';
      previewImportNix();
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

    // Tasks
    $('task-state-filter').onchange = renderTasksView;
    $('refresh-tasks-btn').onclick = refreshAll;
    $('refresh-audit-btn').onclick = refreshAll;

    // Debug panel
    $('debug-launch-form').onsubmit = async (e) => {
      e.preventDefault();
      const key = $('dbg-blueprint-select').value;
      const bp = ui.cache.blueprints.find((b) => b.blueprintKey === key);
      if (!bp) { toast('请先导入至少一个 Agent', 'error'); return; }

      const env = {};
      for (const line of $('dbg-env').value.split('\n')) {
        const idx = line.indexOf('=');
        if (idx > 0) env[line.slice(0, idx).trim()] = line.slice(idx + 1);
      }

      try {
        const inst = await client.createInstallation({
          blueprintKey: key,
          displayName: `${bp.name} · 调试`,
          overrides: {
            model: $('dbg-model').value.trim() || null,
            environment: env,
          },
        });
        const res = await client.createTaskAndRun({
          projectId: ui.selectedProjectId,
          installationId: inst.installationId,
          title: `[DEBUG] ${bp.name}`,
          goal: $('dbg-goal').value.trim(),
          maxDurationSeconds: Number($('dbg-ttl').value || 1800),
          isDebug: true,
        });
        ui.activeRunId = res.run?.runId;
        toast(`已实例化调试容器 ${res.run?.containerName}`, 'success');
        await refreshAll();
      } catch (err) {
        toast(`实例化失败：${err.message}`, 'error');
      }
    };

    const sendChat = async (text) => {
      if (!ui.activeRunId || !text.trim()) return;
      try {
        await client.sendDebugMessage(ui.activeRunId, text.trim());
        $('dbg-chat-input').value = '';
        await refreshAll();
      } catch (err) {
        toast(err.message, 'error');
      }
    };

    $('dbg-chat-form').onsubmit = (e) => {
      e.preventDefault();
      sendChat($('dbg-chat-input').value);
    };
    $('dbg-chat-input').addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && !e.shiftKey) {
        e.preventDefault();
        sendChat($('dbg-chat-input').value);
      }
    });
    document.querySelectorAll('#dbg-quick-bar .chip').forEach((chip) => {
      chip.onclick = () => sendChat(chip.dataset.prompt);
    });
    $('dbg-probe-btn').onclick = () => sendChat('请检查当前实例中安装的所有软件版本与可执行路径');
    $('dbg-cancel-run-btn').onclick = async () => {
      if (!ui.activeRunId) return;
      await client.adminCancelRun(ui.activeRunId);
      toast('已停止调试实例');
      await refreshAll();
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
        mode: $('cfg-mode').value,
        baseUrl: $('cfg-base-url').value.trim(),
        token: $('cfg-token').value.trim(),
        roleMode: $('cfg-role-mode').value,
      });
      closeSettingsModal();
      toast('设置已保存', 'success');
      await refreshAll();
    };
    $('cfg-reset-mock-btn').onclick = async () => {
      if (!confirm('重置所有本地模拟数据为初始状态？')) return;
      client.resetMock();
      ui.activeRunId = null;
      ui.cwd = '/workspace';
      ui.selectedFile = '/workspace/README.md';
      closeSettingsModal();
      toast('模拟数据已重置');
      await refreshAll();
    };
  }

  bindEvents();
  refreshAll();
})();
