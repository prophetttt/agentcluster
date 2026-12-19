'use strict';
const $ = id => document.getElementById(id);
let busy = false;
let timer;
function text(id, value) { $(id).textContent = value; }
function fact(parent, label, value) {
  const row = document.createElement('div');
  const term = document.createElement('dt');
  const detail = document.createElement('dd');
  term.textContent = label;
  detail.textContent = value;
  row.append(term, detail);
  parent.append(row);
}
function chip(parent, label, type = '') {
  const item = document.createElement('span');
  item.className = `chip ${type}`;
  item.textContent = label;
  parent.append(item);
}
function renderAgent(agent) {
  const card = $('agent-template').content.cloneNode(true);
  card.querySelector('h3').textContent = agent.id;
  card.querySelector('.agent-address').textContent = agent.target || '当前 worker';
  const badge = card.querySelector('.badge');
  badge.textContent = agent.online ? '在线' : '不可达';
  if (!agent.online) badge.classList.add('offline');
  const facts = card.querySelector('.agent-facts');
  const profile = agent.profile;
  fact(facts, '配置构造', agent.online ? (profile ? '已加载' : '基础 worker') : '无法确认');
  fact(facts, 'Agent 包', profile ? `${profile.name} · ${profile.version}` : '—');
  fact(facts, 'LLM 模式', agent.online ? (agent.upstreamConfigured ? '供应商已配置' : 'Mock') : '—');
  fact(facts, '探测耗时', agent.latencyMs == null ? '—' : `${agent.latencyMs} ms`);
  const components = card.querySelector('.components');
  if (profile) {
    for (const skill of profile.skills || []) chip(components, skill);
    for (const software of profile.software || []) chip(components, software, 'software');
  }
  if (!components.children.length) chip(components, agent.online ? '未声明组件' : '状态未知', 'software');
  card.querySelector('.agent-note').textContent = agent.online
    ? (profile ? '提示词与 skill 已由运行时加载。' : '未绑定 Agent 包，可加载 profile 构造专用环境。')
    : '探测未成功，请检查容器、网络与 worker 服务。';
  return card;
}
function duration(seconds) {
  if (seconds >= 3600) return `${Math.floor(seconds / 3600)} 小时 ${Math.floor(seconds % 3600 / 60)} 分钟`;
  if (seconds >= 60) return `${Math.floor(seconds / 60)} 分钟`;
  return `${seconds} 秒`;
}
function render(data) {
  if (!Array.isArray(data.agents) || !['gateway', 'worker'].includes(data.role)) throw new Error('状态接口响应格式不正确');
  text('api-state', data.role === 'gateway' ? '运行中' : 'Worker 模式');
  text('api-detail', data.role === 'gateway' ? '网关存活 · SSE 路由已启用' : '当前连接的是单个 worker');
  text('online-count', data.agents.filter(agent => agent.online).length);
  text('total-count', ` / ${data.agents.length}`);
  text('profile-count', data.agents.filter(agent => agent.online && agent.profile).length);
  text('request-count', Number(data.requests).toLocaleString('zh-CN'));
  text('uptime', duration(data.uptimeSeconds));
  const list = $('agent-list');
  list.replaceChildren();
  if (!data.agents.length) {
    const empty = document.createElement('div');
    empty.className = 'empty'; empty.textContent = '尚未配置 Agent 路由。'; list.append(empty);
  }
  for (const agent of data.agents) list.append(renderAgent(agent));
  const offline = data.agents.filter(agent => !agent.online).length;
  $('notice').classList.toggle('error', offline > 0);
  text('notice', offline ? `网关已连接，${offline} 个 Agent 暂时不可达。连通状态不影响现有轮询策略。` : '连接正常。面板只读探测运行环境，不发送模型请求。');
  text('updated', `更新于 ${new Date().toLocaleTimeString('zh-CN', {hour12: false})}`);
}
async function refresh() {
  if (busy) return;
  busy = true; clearTimeout(timer); $('refresh').disabled = true;
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 15000);
  try {
    if (location.protocol === 'file:') throw new Error('请启动网关后访问 http://127.0.0.1:8080/，以加载实时状态');
    const response = await fetch('/api/status', {signal: controller.signal, cache: 'no-store'});
    if (!response.ok) throw new Error(`状态接口返回 HTTP ${response.status}`);
    render(await response.json());
  } catch (error) {
    text('api-state', '无法连接'); text('api-detail', '未取得最新网关状态');
    for (const id of ['online-count', 'profile-count', 'request-count', 'uptime']) text(id, '—');
    text('total-count', ' / —'); text('updated', '数据未更新');
    $('agent-list').replaceChildren();
    const empty = document.createElement('div'); empty.className = 'empty';
    empty.textContent = '暂时无法取得 Agent 状态，恢复连接后将重新加载。'; $('agent-list').append(empty);
    $('notice').classList.add('error');
    text('notice', error.name === 'AbortError' ? '连接超时，请检查网关和 Agent 网络。' : error.message);
  } finally {
    clearTimeout(timeout); busy = false; $('refresh').disabled = false;
    if ($('auto-refresh').checked && location.protocol !== 'file:') timer = setTimeout(refresh, 10000);
  }
}
$('refresh').addEventListener('click', refresh);
$('auto-refresh').addEventListener('change', () => {
  clearTimeout(timer);
  if ($('auto-refresh').checked) refresh();
});
text('endpoint', location.protocol === 'file:' ? '/v1/chat/completions' : `${location.origin}/v1/chat/completions`);
refresh();
