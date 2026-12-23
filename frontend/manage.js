const el = id => document.getElementById(id);
const packagesUrl = '/api/v1/agent-blueprints';
let knownAssets = [];
let pendingPackage;
let editing;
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
  if (!response.ok) {
    const detail = response.status === 422 || response.status === 409 ? await response.text() : '';
    throw new Error(detail || `请求失败：HTTP ${response.status}`);
  }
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
  const assets = await api('/api/v1/assets');
  const list = document.getElementById('asset-list');
  knownAssets = assets;
  list.replaceChildren();

  for (const asset of assets) {

    list.append(item(asset.name, `${asset.kind} · ${asset.resourceRef}`, [
      button('删除', 'danger', async () => {
        if (!confirm(`删除资产 ${asset.name}？`)) return;
        try { await api(`/api/v1/assets/${asset.id}`, 'DELETE'); await refreshAssets(); setStatus('资产已删除'); }
        catch (error) { setStatus(error.message, true); }
      }),
    ]));
  }
  if (!assets.length) list.textContent = '尚无资产';
}

function openDeployment(blueprint) {
  const panel = el('user-deployment');
  const user = el('deployment-user');
  const form = el('deployment-edit');
  const status = el('deployment-status');
  const load = el('deployment-load');
  panel.hidden = false;
  form.hidden = true;
  status.textContent = '';
  el('deployment-title').textContent = '用户部署 · ' + blueprint.name;
  panel.scrollIntoView({block:'start'});
  user.focus();
  let request = 0;
  user.oninput = () => { request++; form.hidden = true; status.textContent = ''; };
  load.onsubmit = async event => {
    event.preventDefault();
    const current = ++request;
    const id = user.value.trim();
    if (!/^[A-Za-z0-9_.-]{1,64}$/.test(id) || ['.', '..'].includes(id)) {
      status.textContent = '用户 ID 无效';
      return;
    }
    const url = '/api/v1/users/' + encodeURIComponent(id) + '/agents/' + blueprint.id + '/settings';
    const active = () => current === request && user.oninput === invalidate;
    const invalidate = user.oninput;
    form.hidden = true;
    status.textContent = '正在读取…';
    try {
      const [data, sources] = await Promise.all([api(url), api('/api/v1/llm-sources')]);
      if (!active()) return;
      const {defaults, overrides, configRevision, blueprintRevision} = data;
      const source = el('deployment-source');
      source.replaceChildren(new Option('跟随蓝图 · ' + (defaults.llm.sourceRef || '未绑定'), ''));
      for (const s of sources) source.add(new Option(s.name, s.id));
      const fields = [];
      function field(parent, kind, key, label, fallback, editable) {
        const row = document.createElement('label');
        row.className = 'field';
        row.textContent = label;
        const input = document.createElement('input');
        if (kind === 'ports') Object.assign(input, {type:'number', min:1, max:65535});
        input.disabled = !editable;
        input.placeholder = String(fallback);
        row.append(input);
        parent.append(row);
        if (editable) fields.push({kind,key,input});
      }
      const ports = el('deployment-ports');
      ports.replaceChildren();
      for (const p of defaults.network.ports) {
        field(ports, 'ports', p.name, [p.name, p.protocol, p.environment, p.editable ? '' : '固定'].filter(Boolean).join(' · '), p.container, p.editable);
      }
      if (!ports.children.length) ports.textContent = '此蓝图未声明监听端口';
      const env = el('deployment-env');
      env.replaceChildren();
      for (const [key,value] of Object.entries(defaults.environment)) field(env,'environment',key,key,value,true);
      function fill(values) {
        selectRef(source, values.sourceRef || '');
        el('deployment-model').value = values.model ?? '';
        el('deployment-model').placeholder = defaults.llm.model || '跟随蓝图';
        el('deployment-idle').value = values.idleTimeoutSeconds ?? '';
        el('deployment-idle').placeholder = defaults.instancePolicy.idleTimeoutSeconds;
        el('deployment-reap').value = String(values.destroyOnIdle ?? '');
        for (const {kind,key,input} of fields) input.value = values[kind]?.[key] ?? '';
      }
      fill(overrides);
      el('deployment-reset').onclick = () => fill({});
      el('deployment-version').textContent = id + ' · 蓝图版本 ' + blueprintRevision + ' · 用户配置版本 ' + configRevision;
      form.hidden = false;
      status.textContent = '';
      form.onsubmit = async event => {
        event.preventDefault();
        if (!active()) return;
        const idle = el('deployment-idle').value;
        const reap = el('deployment-reap').value;
        const values = {ports:Object.create(null),environment:Object.create(null),sourceRef:source.value || null,
          model:el('deployment-model').value.trim() || null, idleTimeoutSeconds:idle === '' ? null : Number(idle),
          destroyOnIdle:reap === '' ? null : reap === 'true'};
        for (const {kind,key,input} of fields) {
          if (input.value !== '') values[kind][key] = kind === 'ports' ? input.valueAsNumber : input.value;
        }
        const save = form.querySelector('button');
        save.disabled = true;
        try {
          const result = await api(url, 'PUT', {blueprintRevision,configRevision,overrides:values});
          if (!active()) return;
          form.hidden = true;
          status.textContent = result.configRevision === configRevision ? '生效配置未变化。' :
            '已保存版本 ' + result.configRevision + '。旧实例已停止接收新 Run。';
        } catch (error) {
          if (active()) status.textContent = error.message.includes('409') ? '保存冲突，请检查端口占用、Source、旧版容器或重新读取配置。' : error.message;
        } finally { save.disabled = false; }
      };
    } catch (error) { if (active()) status.textContent = error.message; }
  };
}

async function refreshBlueprints() {
  const blueprints = await api('/api/v1/agent-blueprints');
  const list = document.getElementById('blueprint-list');
  list.replaceChildren();
  for (const blueprint of blueprints) {
    list.append(item(blueprint.name, `#${blueprint.id} · ${blueprint.agentId} · ${blueprint.instancePolicy.mode} · ${blueprint.nixFileName} · Source ${blueprint.llmSourceId || '未绑定'} · ${blueprint.networkMode} · ${blueprint.filesystemMode} · engine ${blueprint.streamLoopEngine}`, [
      button('蓝图配置', 'secondary', () => openPackage(blueprint.id)),
      button('用户部署', 'secondary', () => openDeployment(blueprint)),
      button('导出原包', 'secondary', () => exportPackage(blueprint.id)),
      button('部署参数', 'secondary', () => exportPackage(blueprint.id, true)),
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
  const selected = select.value;
  select.replaceChildren(new Option('暂不绑定', ''));
  for (const source of sources) select.add(new Option(source.name, source.id));
  selectRef(select,selected);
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
  setupPackages();
  document.getElementById('asset-form').addEventListener('submit', async event => {
    event.preventDefault();
    try {
      await api('/api/v1/assets', 'POST', {
        name: document.getElementById('asset-name').value.trim(),
        kind: document.getElementById('asset-kind').value,
        resourceRef: document.getElementById('asset-ref').value.trim(),
      });
      event.target.reset();
      await refreshAssets();
      setStatus('资产已登记');
    } catch (error) { setStatus(error.message, true); }
  });
}

function selectRef(select, ref) {
  select.querySelector('option[data-unavailable]')?.remove();
  if (ref && !Array.from(select.options).some(option => option.value === ref)) {
    const missing = new Option(ref + ' · 请重新绑定', ref);
    missing.dataset.unavailable = 'true';
    select.add(missing);
  }
  select.value = ref || '';
}

function addBinding(kind, data = {}) {
  const mount = kind === 'mounts';
  const row = document.createElement('div');
  row.className = 'binding';
  const ref = document.createElement(mount ? 'input' : 'select');
  if (mount) {
    ref.placeholder = '目录引用';
    ref.value = data.sourceRef || '';
  } else {
    ref.add(new Option('选择数据库', ''));
    for (const asset of knownAssets.filter(asset => ['sqlite', 'postgres', 'mysql'].includes(asset.kind))) ref.add(new Option(asset.name, asset.resourceRef));
    selectRef(ref, data.assetRef);
  }
  const target = document.createElement('input');
  target.placeholder = mount ? '/mnt/projects' : 'DATABASE_URL';
  target.value = (mount ? data.target : data.env) || '';
  const mode = document.createElement('select');
  mode.add(new Option('只读', mount ? 'ro' : 'read-only'));
  mode.add(new Option('读写', mount ? 'rw' : 'read-write'));
  mode.value = data.mode || data.access || mode.options[0].value;
  ref.required = target.required = true;
  ref.setAttribute('aria-label', mount ? '目录引用' : '数据库资产');
  target.setAttribute('aria-label', mount ? '挂载路径' : '数据库环境变量');
  mode.setAttribute('aria-label', '访问权限');
  row.append(ref, target, mode, button('移除', 'danger', () => row.remove()));
  el(kind).append(row);
}

function fillSettings(settings) {
  const { llm, network, filesystem, instancePolicy, environment, databases, secrets } = settings;
  selectRef(el('blueprint-source'), llm.sourceRef);
  el('network-mode').value = network.mode;
  el('policy').value = instancePolicy.mode;
  el('max-instances').value = instancePolicy.maxInstances;
  el('max-tasks').value = 1;
  el('idle').value = instancePolicy.idleTimeoutSeconds;
  el('reap').checked = instancePolicy.destroyOnIdle;
  el('env').value = Object.entries(environment).map(([k,v]) => k + '=' + v).join('\n');
  el('mounts').replaceChildren();
  el('bindings').replaceChildren();
  for (const m of filesystem.mounts) addBinding('mounts', m);
  for (const db of databases) addBinding('bindings', db);
  const { mounts, ...storage } = filesystem;
  const { mode, ports, ...routing } = network;
  el('listeners').textContent = ports.map(p => p.protocol + '/' + p.container).join(', ') || '无';
  el('advanced').value = JSON.stringify({ network: routing, filesystem: storage, secrets, model: llm.model }, null, 2);
  el('editor-message').textContent = '';
}

function readSettings() {
  const environment = Object.create(null);
  for (const line of el('env').value.split('\n')) {
    if (!line.trim()) continue;
    const index = line.indexOf('=');
    const key = line.slice(0,index).trim();
    if (index < 1 || Object.hasOwn(environment, key)) throw new Error('每行填写一个不重复的 KEY=value');
    environment[key] = line.slice(index+1);
  }
  const { network, filesystem, secrets, model } = JSON.parse(el('advanced').value);
  network.mode = el('network-mode').value;
  if (network.mode === 'none') { network.internet = false; network.dns = []; }
  network.ports = editing.settings.network.ports;
  const rows = id => Array.from(el(id).children, row => Array.from(row.querySelectorAll('input,select'), input => input.value.trim()));
  filesystem.mounts = rows('mounts').map(([sourceRef,target,mode]) => ({sourceRef,target,mode}));
  return {
    network, filesystem, environment, secrets,
    llm: { mode: 'gateway', sourceRef: el('blueprint-source').value || null, model },
    databases: rows('bindings').map(([assetRef,env,access]) => ({assetRef,env,access})),
    instancePolicy: {
      mode: el('policy').value, maxInstances: el('max-instances').valueAsNumber,
      maxConcurrentTasks: el('max-tasks').valueAsNumber, idleTimeoutSeconds: el('idle').valueAsNumber,
      destroyOnIdle: el('reap').checked,
    },
  };
}

async function openPackage(id) {
  try {
    const current = id ? await api(packagesUrl + '/' + id) : null;
    const pkg = current ? current.package : pendingPackage;
    if (!pkg) throw new Error('此草稿只有原始 Nix 文件，请先按 v1 格式重新导入');
    const {build,settings} = await api(packagesUrl + '/preview','POST',pkg);
    await refreshImport();
    editing = {id, pkg, settings};
    el('edit-mode').textContent = id ? '编辑部署配置 · #' + id : '新建部署';
    el('agent-title').textContent = (build.metadata.displayName || build.metadata.name) + ' · ' + build.metadata.version;
    el('build-summary').textContent = [build.engine.executable, ...build.software, ...build.skills.map(s => s.name)].join(' · ');
    el('build-code').textContent = JSON.stringify(build,null,2) + '\n\n' + pkg.files['agent.nix'];
    fillSettings(current?.settings || settings);
    el('editor').hidden = false;
    el('editor').scrollIntoView({block:'start'});
    setStatus('已解析，请确认部署配置');
  } catch (error) { setStatus(error.message,true); }
}

async function exportPackage(id, settingsOnly = false) {
  try {
    const current = await api(packagesUrl + '/' + id);
    const link = document.createElement('a');
    if (settingsOnly && !current.settings) throw new Error('旧草稿没有 v1 部署配置');
    const data = settingsOnly ? JSON.stringify(current.settings,null,2) : current.package ? JSON.stringify(current.package,null,2) : current.nixSource;
    link.href = URL.createObjectURL(new Blob([data], {type:'application/octet-stream'}));
    link.download = settingsOnly ? current.name + '.settings.json' : current.package ? current.name + '.agent.json' : 'agent.nix';
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
  } catch (error) { setStatus(error.message,true); }
}

async function choosePackage(load) {
  el('inspect').disabled = true;
  el('editor').hidden = true;
  el('file-list').textContent = '';
  try {
    const pkg = await load();
    if (typeof pkg?.files?.['agent.nix'] !== 'string') throw new Error('缺少 agent.nix');
    pendingPackage = pkg;
    el('file-list').textContent = '将上传以下文件：' + Object.keys(pkg.files).join('、');
    el('inspect').disabled = false;
    setStatus('请检查文件列表后解析');
  } catch (error) { setStatus(error.message,true); }
}

function setupPackages() {
  const decode = bytes => new TextDecoder('utf-8',{fatal:true}).decode(bytes);
  el('nix-file').onchange = event => choosePackage(async () => {
    el('nix-dir').value = '';
    const file = event.target.files[0];
    if (!file || file.size > 2*1024*1024) throw new Error('请选择不超过 2 MiB 的 Nix 或 JSON 文件');
    const text = decode(await file.arrayBuffer());
    return file.name.endsWith('.nix') ? {files:{'agent.nix':text}} : JSON.parse(text);
  });
  el('nix-dir').onchange = event => choosePackage(async () => {
    el('nix-file').value = '';
    const files = Object.create(null);
    let bytes = 0;
    for (const file of event.target.files) {
      const path = file.webkitRelativePath.split('/').slice(1).join('/');
      if (path.split('/').some(name => name.startsWith('.')) || path.endsWith('.env') || path.endsWith('.agent.json') || path.endsWith('.settings.json')) continue;
      bytes += file.size;
      if (bytes > 1024*1024 || Object.keys(files).length >= 128) throw new Error('目录超过 128 个文件或 1 MiB');
      files[path] = decode(await file.arrayBuffer());
    }
    return {files};
  });
  el('git-load').onclick = () => choosePackage(async () => {
    const url = new URL(el('git-package').value.trim());
    if (url.origin !== 'https://raw.githubusercontent.com' || !/^\/[^/]+\/[^/]+\/[a-f0-9]{40}\/.+\.agent\.json$/i.test(url.pathname)) {
      throw new Error('请提供 raw.githubusercontent.com 上固定到 40 位提交哈希的 .agent.json 地址');
    }
    const response = await fetch(url,{credentials:'omit',redirect:'error',referrerPolicy:'no-referrer'});
    if (!response.ok) throw new Error('无法获取 GitHub 包');
    const reader = response.body.getReader();
    let size = 0;
    const chunks = [];
    while (true) {
      const {done, value} = await reader.read();
      if (done) break;
      size += value.length;
      if (size > 2*1024*1024) {
        await reader.cancel();
        throw new Error('包文件超过 2 MiB');
      }
      chunks.push(value);
    }
    return JSON.parse(decode(await new Blob(chunks).arrayBuffer()));
  });
  el('inspect').onclick = () => openPackage(null);
  el('add-mount').onclick = () => addBinding('mounts');
  el('add-binding').onclick = () => addBinding('bindings');
  el('restore').onclick = () => fillSettings(editing.settings);
  el('cancel').onclick = () => { el('editor').hidden = true; };
  el('blueprint-form').onsubmit = async event => {
    event.preventDefault();
    const submit = event.submitter;
    if (submit) submit.disabled = true;
    try {
      const settings = readSettings();
      if (editing.id) await api(packagesUrl + '/' + editing.id, 'PUT',settings);
      else await api(packagesUrl,'POST',{package:editing.pkg,settings});
      el('editor').hidden = true;
      await refreshBlueprints();
      setStatus('已保存部署配置');
      el('blueprint-list').scrollIntoView({block:'center'});
    } catch (error) {
      el('editor-message').textContent = error.message;
    } finally {
      if (submit) submit.disabled = false;
    }
  };
}

if (token.value) refresh();
