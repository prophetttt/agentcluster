const token = document.getElementById('token');
const statusLine = document.getElementById('status');
token.value = sessionStorage.getItem('agentcluster-admin-token') || '';

function setStatus(message, error = false) {
  statusLine.textContent = message;
  statusLine.classList.toggle('error', error);
}

async function api(path, method = 'GET', body) {
  const response = await fetch(path, {
    method,
    headers: {
      Authorization: `Bearer ${token.value}`,
      ...(body ? { 'Content-Type': 'application/json' } : {}),
    },
    body: body ? JSON.stringify(body) : undefined,
    cache: 'no-store',
  });
  if (!response.ok) throw new Error(`请求失败：HTTP ${response.status}`);
  return response.status === 204 ? null : response.json();
}

function button(label, className, action) {
  const element = document.createElement('button');
  element.type = 'button';
  element.className = `button small ${className}`;
  element.textContent = label;
  element.addEventListener('click', action);
  return element;
}

function item(title, detail, actions = []) {
  const row = document.createElement('div');
  row.className = 'item';
  const text = document.createElement('div');
  const heading = document.createElement('strong');
  heading.textContent = title;
  const small = document.createElement('small');
  small.textContent = detail;
  text.append(heading, small);
  const controls = document.createElement('div');
  controls.className = 'actions';
  controls.append(...actions);
  row.append(text, controls);
  return row;
}

async function refreshSources() {
  const sources = await api('/api/v1/llm-sources');
  const list = document.getElementById('source-list');
  list.replaceChildren();
  for (const source of sources) {
    list.append(item(source.name, `${source.id} · ${source.protocol} · ${source.upstreamBase} · Key ${source.hasProviderKey ? '已设置' : '未设置'}`, [
      button('编辑', 'secondary', () => {
        document.getElementById('source-id').value = source.id;
        document.getElementById('source-name').value = source.name;
        document.getElementById('source-upstream').value = source.upstreamBase;
        document.getElementById('source-protocol').value = source.protocol;
        document.getElementById('source-key').value = '';
        document.getElementById('source-id').focus();
      }),
      button('停用', 'danger', async () => {
        if (!confirm(`停用 Source ${source.name} 并清空其 API Key？已绑定的 Agent 草稿会阻止停用。`)) return;
        try { await api(`/api/v1/llm-sources/${encodeURIComponent(source.id)}`, 'DELETE'); await refreshSources(); setStatus('Source 已停用'); }
        catch (error) { setStatus(error.message, true); }
      }),
    ]));
  }
  if (!sources.length) list.textContent = '尚无 Source';
  return sources;
}

async function refreshUsage() {
  const params = new URLSearchParams();
  const agent = document.getElementById('usage-agent').value.trim();
  const task = document.getElementById('usage-task').value.trim();
  if (agent) params.set('agentId', agent);
  const user = document.getElementById("usage-user").value.trim();
  if (user) params.set("userId", user);
  if (task) params.set('taskId', task);
  const usage = await api(`/api/v1/usage/summary?${params}`);
  document.getElementById('usage-summary').textContent =
    `请求 ${usage.requestCount} · 上游尝试 ${usage.attemptCount}（进行中 ${usage.pendingAttempts}） · 用量未知 ${usage.unknownUsageAttempts} 次 · 用量部分已知 ${usage.partialUsageAttempts} 次 · 已知输入 ${usage.inputTokensKnown} tokens · 已知输出 ${usage.outputTokensKnown} tokens · 缓存读取 ${usage.cacheReadTokensKnown} tokens · 思考 ${usage.reasoningTokensKnown} tokens`;
}

async function refreshAssets() {
  const assets = await api('/api/v1/database-assets');
  const list = document.getElementById('asset-list');
  const select = document.getElementById('blueprint-asset');
  list.replaceChildren();
  select.replaceChildren(new Option('不绑定', ''));
  for (const asset of assets) {
    select.add(new Option(`${asset.name} · ${asset.kind}`, String(asset.id)));
    list.append(item(asset.name, `${asset.kind} · ${asset.connectionRef}`, [
      button('删除', 'danger', async () => {
        if (!confirm(`删除数据库资产 ${asset.name}？`)) return;
        try { await api(`/api/v1/database-assets/${asset.id}`, 'DELETE'); await refreshAssets(); setStatus('数据库资产已删除'); }
        catch (error) { setStatus(error.message, true); }
      }),
    ]));
  }
  if (!assets.length) list.textContent = '尚无数据库资产';
}

async function refreshBlueprints() {
  const blueprints = await api('/api/v1/agent-blueprints');
  const list = document.getElementById('blueprint-list');
  list.replaceChildren();
  for (const blueprint of blueprints) {
    list.append(item(blueprint.name, `#${blueprint.id} · ${blueprint.agentId} · ${blueprint.instancePolicy.mode} · ${blueprint.nixFileName} · Source ${blueprint.llmSourceId || '未绑定'} · ${blueprint.networkMode} · ${blueprint.filesystemMode} · engine ${blueprint.streamLoopEngine}`, [
      button('查看 Nix', 'secondary', async () => {
        try {
          const current = await api(`/api/v1/agent-blueprints/${blueprint.id}`);
          document.getElementById('blueprint-code').textContent = current.nixSource;
          document.getElementById('blueprint-detail').hidden = false;
        } catch (error) { setStatus(error.message, true); }
      }),
      button('删除', 'danger', async () => {
        if (!confirm(`删除 Agent 草稿 ${blueprint.name}？`)) return;
        try { await api(`/api/v1/agent-blueprints/${blueprint.id}`, 'DELETE'); await refreshBlueprints(); setStatus('Agent 草稿已删除'); }
        catch (error) { setStatus(error.message, true); }
      }),
    ]));
  }
  if (!blueprints.length) list.textContent = '尚无 Agent 草稿';
}

async function refreshImport() {
  const sources = await api('/api/v1/llm-sources');
  const select = document.getElementById('blueprint-source');
  select.replaceChildren(new Option('暂不绑定', ''));
  for (const source of sources) select.add(new Option(source.name, source.id));
  await Promise.all([refreshAssets(), refreshBlueprints()]);
}

async function refresh() {
  try {
    if (document.body.dataset.page === 'sources') await Promise.all([refreshSources(), refreshUsage()]);
    else await refreshImport();
    sessionStorage.setItem('agentcluster-admin-token', token.value);
    setStatus('已连接，数据已刷新');
  } catch (error) { setStatus(error.message, true); }
}

document.getElementById('connect').addEventListener('click', refresh);

if (document.body.dataset.page === 'sources') {
  document.getElementById('usage-form').addEventListener('submit', async event => {
    event.preventDefault();
    try { await refreshUsage(); setStatus('用量已更新'); }
    catch (error) { setStatus(error.message, true); }
  });
  document.getElementById('source-reset').addEventListener('click', () => document.getElementById('source-form').reset());
  document.getElementById('source-form').addEventListener('submit', async event => {
    event.preventDefault();
    const key = document.getElementById('source-key').value;
    try {
      await api('/api/v1/llm-sources', 'POST', {
        id: document.getElementById('source-id').value.trim(),
        name: document.getElementById('source-name').value.trim(),
        protocol: document.getElementById('source-protocol').value,
        upstreamBase: document.getElementById('source-upstream').value.trim(),
        providerKey: key || null,
      });
      document.getElementById('source-key').value = '';
      await refreshSources();
      setStatus('Source 已保存；新请求即可选择该 Source');
    } catch (error) { setStatus(error.message, true); }
  });
} else {
  document.getElementById('filesystem-mode').addEventListener('change', event => {
    document.getElementById('filesystem-ref').required = event.target.value !== 'isolated';
  });
  document.getElementById('asset-form').addEventListener('submit', async event => {
    event.preventDefault();
    try {
      await api('/api/v1/database-assets', 'POST', {
        name: document.getElementById('asset-name').value.trim(),
        kind: document.getElementById('asset-kind').value,
        connectionRef: document.getElementById('asset-ref').value.trim(),
      });
      event.target.reset();
      await refreshAssets();
      setStatus('数据库资产已登记');
    } catch (error) { setStatus(error.message, true); }
  });
  document.getElementById('blueprint-form').addEventListener('submit', async event => {
    event.preventDefault();
    const file = document.getElementById('nix-file').files[0];
    if (!file || !file.name.endsWith('.nix') || file.size > 256 * 1024) {
      setStatus('请选择不超过 256 KiB 的 .nix 文件', true);
      return;
    }
    try {
      await api('/api/v1/agent-blueprints', 'POST', {
        name: document.getElementById('blueprint-name').value.trim(),
        nixFileName: file.name,
        nixSource: await file.text(),
        instancePolicy: {
          mode: document.getElementById('policy').value,
          maxInstances: document.getElementById('max-instances').valueAsNumber,
          maxConcurrentTasks: document.getElementById('max-tasks').valueAsNumber,
          idleTimeoutSeconds: document.getElementById('idle').valueAsNumber,
          destroyOnIdle: document.getElementById('reap').checked,
        },
        streamLoopEngine: document.getElementById('stream-engine').value.trim(),
        llmSourceId: document.getElementById('blueprint-source').value || null,
        networkMode: document.getElementById('network-mode').value,
        filesystemMode: document.getElementById('filesystem-mode').value,
        filesystemRef: document.getElementById('filesystem-ref').value.trim() || null,
        databaseAssetId: Number(document.getElementById('blueprint-asset').value) || null,
      });
      event.target.reset();
      await refreshBlueprints();
      setStatus('Agent 草稿已保存；尚未构建或启动');
    } catch (error) { setStatus(error.message, true); }
  });
}

if (token.value) refresh();
