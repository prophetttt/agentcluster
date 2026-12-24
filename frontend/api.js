(function (global) {
  'use strict';

  const CONFIG_KEY = 'agentcluster_client_config_v1';

  function defaultConfig() {
    return {
      baseUrl: '', // Empty = same-origin; set e.g. http://127.0.0.1:8080 for cross-origin dev
      token: '',   // Optional Bearer token (empty when backend runs with --no-auth)
    };
  }

  function loadConfig() {
    try {
      const saved = JSON.parse(localStorage.getItem(CONFIG_KEY) || '{}');
      return {
        baseUrl: typeof saved.baseUrl === 'string' ? saved.baseUrl : '',
        token: typeof saved.token === 'string' ? saved.token : '',
      };
    } catch {
      return defaultConfig();
    }
  }

  function saveConfig(cfg) {
    localStorage.setItem(CONFIG_KEY, JSON.stringify({
      baseUrl: cfg.baseUrl || '',
      token: cfg.token || '',
    }));
  }

  /**
   * Real-backend-only API client aligned with docs/api/openapi.json (v1).
   * Note: Blueprint import/preview/delete currently use the control plane's
   * existing /api/v1/agent-blueprints routes because /api/v1/admin/blueprints
   * is not yet exposed in openapi.json.
   */
  class AgentclusterClient {
    constructor() {
      this.config = loadConfig();
      this.me = null;
      this.blueprints = [];
      this.connected = false;
      this.lastError = null;
    }

    updateConfig(partial) {
      this.config = {
        baseUrl: typeof partial.baseUrl === 'string' ? partial.baseUrl.trim() : this.config.baseUrl,
        token: typeof partial.token === 'string' ? partial.token.trim() : this.config.token,
      };
      saveConfig(this.config);
    }

    getBaseUrl() {
      return (this.config.baseUrl || '').replace(/\/+$/, '');
    }

    isAdmin() {
      return Array.isArray(this.me?.platformRoles) && this.me.platformRoles.includes('admin');
    }

    async fetchJson(path, options = {}) {
      const base = this.getBaseUrl();
      const headers = { ...(options.headers || {}) };
      if (options.body && !headers['Content-Type']) {
        headers['Content-Type'] = 'application/json';
      }
      if (this.config.token) {
        headers.Authorization = `Bearer ${this.config.token}`;
      }
      const res = await fetch(`${base}${path}`, {
        ...options,
        headers,
        cache: 'no-store',
      });
      if (!res.ok) {
        let detail = '';
        const text = await res.text();
        if (text) {
          try {
            const problem = JSON.parse(text);
            detail = problem.detail || problem.title || text;
          } catch {
            detail = text;
          }
        }
        const err = new Error(`HTTP ${res.status}${detail ? `: ${detail}` : ` ${res.statusText}`}`);
        err.status = res.status;
        throw err;
      }
      if (res.status === 204) return null;
      const contentType = res.headers.get('content-type') || '';
      if (!contentType.includes('application/json')) {
        const text = await res.text();
        return text ? JSON.parse(text) : null;
      }
      return res.json();
    }

    // ---- /api/v1/me ----
    async getMe() {
      const me = await this.fetchJson('/api/v1/me');
      this.me = me;
      this.connected = true;
      this.lastError = null;
      return me;
    }

    async getResources() {
      return this.fetchJson('/api/v1/me/resources');
    }

    async getNetwork() {
      return this.fetchJson('/api/v1/me/network');
    }

    async getUsageSummary() {
      return this.fetchJson('/api/v1/me/usage/summary');
    }

    // ---- /api/v1/me/projects ----
    async listProjects() {
      return this.fetchJson('/api/v1/me/projects');
    }

    async createProject(name) {
      return this.fetchJson('/api/v1/me/projects', {
        method: 'POST',
        body: JSON.stringify({ name: String(name).trim() }),
      });
    }

    async patchProject(projectId, name) {
      return this.fetchJson(`/api/v1/me/projects/${encodeURIComponent(projectId)}`, {
        method: 'PATCH',
        body: JSON.stringify({ name: String(name).trim() }),
      });
    }

    // ---- Blueprints (/api/v1/me/blueprints + existing /api/v1/agent-blueprints) ----
    async listBlueprints() {
      const [publicList, adminList] = await Promise.all([
        this.fetchJson('/api/v1/me/blueprints'),
        this.fetchJson('/api/v1/agent-blueprints').catch(() => []),
      ]);
      const adminById = new Map((adminList || []).map((b) => [b.id, b]));
      const merged = (publicList || []).map((item) => {
        const detail = adminById.get(item.id) || {};
        return {
          ...item,
          agentKey: detail.agentKey || item.blueprintKey,
          nixFileName: detail.nixFileName || 'agent.nix',
          networkMode: detail.networkMode || 'bridge',
          filesystemMode: detail.filesystemMode || 'isolated',
          streamLoopEngine: detail.streamLoopEngine || 'codex',
          llmSourceId: detail.llmSourceId || null,
          instancePolicy: detail.instancePolicy || null,
        };
      });
      this.blueprints = merged;
      return merged;
    }

    async getBlueprintDetail(id) {
      return this.fetchJson(`/api/v1/agent-blueprints/${encodeURIComponent(id)}`);
    }

    async previewBlueprintPackage(pkg) {
      return this.fetchJson('/api/v1/agent-blueprints/preview', {
        method: 'POST',
        body: JSON.stringify(pkg),
      });
    }

    async importBlueprint({ nixSource, extraFiles = {} }) {
      const pkg = { files: { 'agent.nix': nixSource, ...extraFiles } };
      return this.fetchJson('/api/v1/agent-blueprints', {
        method: 'POST',
        body: JSON.stringify({ package: pkg }),
      });
    }

    async deleteBlueprint(blueprint) {
      const id = typeof blueprint === 'object' && blueprint !== null ? blueprint.id : blueprint;
      if (id == null) throw new Error('缺少蓝图 ID');
      return this.fetchJson(`/api/v1/agent-blueprints/${encodeURIComponent(id)}`, {
        method: 'DELETE',
      });
    }

    // ---- /api/v1/me/installations ----
    async listInstallations() {
      return this.fetchJson('/api/v1/me/installations');
    }

    async getInstallation(installationId) {
      return this.fetchJson(`/api/v1/me/installations/${encodeURIComponent(installationId)}`);
    }

    async getSettings(installationId) {
      return this.fetchJson(`/api/v1/me/installations/${encodeURIComponent(installationId)}/settings`);
    }

    async putSettings(installationId, edit) {
      return this.fetchJson(`/api/v1/me/installations/${encodeURIComponent(installationId)}/settings`, {
        method: 'PUT',
        body: JSON.stringify(edit),
      });
    }

    async upgradeInstallation(installationId, revisionId, configRevision) {
      return this.fetchJson(`/api/v1/me/installations/${encodeURIComponent(installationId)}/upgrade`, {
        method: 'POST',
        body: JSON.stringify({ revisionId, configRevision }),
      });
    }

    async createInstallation({ blueprintKey, displayName, revisionId = null, overrides = null }) {
      const body = { blueprintKey, displayName };
      if (revisionId != null) body.revisionId = Number(revisionId);
      const inst = await this.fetchJson('/api/v1/me/installations', {
        method: 'POST',
        body: JSON.stringify(body),
      });

      if (overrides) {
        const cleanOverrides = {
          ports: overrides.ports || {},
          environment: overrides.environment || {},
          sourceRef: overrides.sourceRef || null,
          model: overrides.model || null,
          idleTimeoutSeconds: overrides.idleTimeoutSeconds ?? null,
          destroyOnIdle: overrides.destroyOnIdle ?? null,
        };
        const hasOverrides =
          Object.keys(cleanOverrides.ports).length > 0 ||
          Object.keys(cleanOverrides.environment).length > 0 ||
          cleanOverrides.sourceRef !== null ||
          cleanOverrides.model !== null ||
          cleanOverrides.idleTimeoutSeconds !== null ||
          cleanOverrides.destroyOnIdle !== null;
        if (hasOverrides) {
          await this.putSettings(inst.installationId, {
            blueprintRevision: inst.installedRevisionId,
            configRevision: inst.configRevision ?? 0,
            overrides: cleanOverrides,
          });
        }
      }
      return inst;
    }

    async deleteInstallation(installationId) {
      return this.fetchJson(`/api/v1/me/installations/${encodeURIComponent(installationId)}`, {
        method: 'DELETE',
      });
    }

    // ---- /api/v1/me/tasks & /api/v1/me/runs ----
    async listTasks(params = {}) {
      const q = new URLSearchParams();
      if (params.projectId != null && params.projectId !== '') q.set('projectId', params.projectId);
      if (params.state) q.set('state', params.state);
      if (params.installationId) q.set('installationId', params.installationId);
      if (params.cursor) q.set('cursor', params.cursor);
      if (params.limit) q.set('limit', params.limit);
      const qs = q.toString();
      return this.fetchJson(`/api/v1/me/tasks${qs ? `?${qs}` : ''}`);
    }

    async getTask(taskId) {
      return this.fetchJson(`/api/v1/me/tasks/${encodeURIComponent(taskId)}`);
    }

    async createTask({ projectId, installationId, title, goal, maxDurationSeconds = 900, maxAttempts = 3 }) {
      return this.fetchJson('/api/v1/me/tasks', {
        method: 'POST',
        body: JSON.stringify({
          projectId: Number(projectId),
          installationId,
          title,
          goal,
          maxDurationSeconds: Number(maxDurationSeconds),
          maxAttempts: Number(maxAttempts),
        }),
      });
    }

    async cancelTask(taskId) {
      return this.fetchJson(`/api/v1/me/tasks/${encodeURIComponent(taskId)}/cancel`, { method: 'POST' });
    }

    async retryTask(taskId) {
      return this.fetchJson(`/api/v1/me/tasks/${encodeURIComponent(taskId)}/retry`, { method: 'POST' });
    }

    async acceptTask(taskId, decision, comment = null, reworkGoal = null) {
      const body = { decision };
      if (comment) body.comment = comment;
      if (reworkGoal) body.reworkGoal = reworkGoal;
      return this.fetchJson(`/api/v1/me/tasks/${encodeURIComponent(taskId)}/acceptance`, {
        method: 'POST',
        body: JSON.stringify(body),
      });
    }

    async listTaskRuns(taskId) {
      return this.fetchJson(`/api/v1/me/tasks/${encodeURIComponent(taskId)}/runs`);
    }

    async listTaskEvents(taskId, after = 0, limit = 100) {
      const q = new URLSearchParams();
      if (after) q.set('after', String(after));
      if (limit) q.set('limit', String(limit));
      const qs = q.toString();
      return this.fetchJson(`/api/v1/me/tasks/${encodeURIComponent(taskId)}/events${qs ? `?${qs}` : ''}`);
    }

    async getRun(runId) {
      return this.fetchJson(`/api/v1/me/runs/${encodeURIComponent(runId)}`);
    }

    async getRunResult(runId) {
      return this.fetchJson(`/api/v1/me/runs/${encodeURIComponent(runId)}/result`);
    }

    // ---- /api/v1/admin ----
    async adminListRuns(params = {}) {
      const q = new URLSearchParams();
      if (params.userId) q.set('userId', params.userId);
      if (params.state) q.set('state', params.state);
      if (params.installationId) q.set('installationId', params.installationId);
      if (params.limit) q.set('limit', params.limit);
      const qs = q.toString();
      return this.fetchJson(`/api/v1/admin/runs${qs ? `?${qs}` : ''}`);
    }

    async adminGetRun(runId) {
      return this.fetchJson(`/api/v1/admin/runs/${encodeURIComponent(runId)}`);
    }

    async adminCancelRun(runId) {
      return this.fetchJson(`/api/v1/admin/runs/${encodeURIComponent(runId)}/cancel`, { method: 'POST' });
    }

    async adminListUserInstances(userId) {
      const targetId = userId || this.me?.userId;
      if (!targetId) return [];
      return this.fetchJson(`/api/v1/admin/users/${encodeURIComponent(targetId)}/instances`);
    }

    async adminAuditLog(limit = 50) {
      return this.fetchJson(`/api/v1/admin/audit-log?limit=${encodeURIComponent(limit)}`);
    }
  }

  global.AgentclusterClient = AgentclusterClient;
})(window);
