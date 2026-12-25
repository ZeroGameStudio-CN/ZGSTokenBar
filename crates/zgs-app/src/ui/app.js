(() => {
  const PROV_COLORS = {
    codex: '#10a37f', agy: '#60a5fa', antigravity: '#60a5fa',
    grok: '#38bdf8', claude: '#d97757', copilot: '#a78bfa',
    cursor: '#34d399', deepseek: '#4f8cff'
  };
  const PROV_NAMES = {
    codex: 'Codex', agy: 'AGY', antigravity: 'AGY',
    grok: 'Grok', claude: 'Claude', copilot: 'Copilot',
    cursor: 'Cursor', deepseek: 'DeepSeek'
  };

  let state = {
    view: 'usage',
    pinned: false,
    locale: 'zh-CN',
    light: false,
    selectedProvider: '',
    period: 'week',
    grain: 'daily',
    search: '',
    routerScope: 'today',
    routerProject: 'all',
    routerSearch: '',
    routerHistory: null,
    modalJson: null,
    heatHover: '',
    data: null,
  };

  function post(action, payload = {}) {
    if (window.chrome && window.chrome.webview) {
      window.chrome.webview.postMessage({ action, ...payload });
    }
  }

  function zh() { return (state.locale || 'zh-CN').toLowerCase().startsWith('zh'); }
  function t(c, e) { return zh() ? c : e; }
  function fmtTok(n) {
    if (n == null || !isFinite(n)) return '—';
    const a = Math.abs(n);
    if (a >= 1e12) return (n / 1e12).toFixed(2) + 'T';
    if (a >= 1e9) return (n / 1e9).toFixed(2) + 'B';
    if (a >= 1e6) return (n / 1e6).toFixed(2) + 'M';
    if (a >= 1e3) return (n / 1e3).toFixed(1) + 'K';
    return String(Math.round(n));
  }
  function fmtBytes(b) {
    if (b == null || !isFinite(b)) return '—';
    const units = ['B', 'KB', 'MB', 'GB', 'TB'];
    let v = Math.max(0, b), i = 0;
    while (v >= 1024 && i < units.length - 1) { v /= 1024; i++; }
    return (v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2)) + ' ' + units[i];
  }
  function fmtReset(iso) {
    if (!iso) return '—';
    const ms = Date.parse(iso) - Date.now();
    if (!isFinite(ms)) return '—';
    if (ms <= 0) return t('即将重置', 'Resetting');
    const mins = Math.floor(ms / 60000);
    if (mins < 60) return `${mins}m`;
    const hrs = Math.floor(mins / 60);
    if (hrs < 48) return `${hrs}h ${mins % 60}m`;
    return `${Math.floor(hrs / 24)}d ${hrs % 24}h`;
  }
  function esc(s) {
    return String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  }

  function renderSparkline(points, color) {
    const pts = (points && points.length > 1) ? points : [0, 0];
    const max = Math.max(10, ...pts) * 1.1;
    const w = 270, h = 40;
    const coords = pts.map((v, i) => [
      (i / (pts.length - 1)) * w,
      h - 2 - ((Math.max(0, v) / max) * (h - 6))
    ]);
    const line = coords.map((p, i) => `${i ? 'L' : 'M'}${p[0].toFixed(1)},${p[1].toFixed(1)}`).join(' ');
    const area = `${line} L${w},${h} L0,${h} Z`;
    return `<svg class="spark-svg" viewBox="0 0 ${w} ${h}" preserveAspectRatio="none">
      <defs><linearGradient id="sg" x1="0" y1="0" x2="0" y2="1">
        <stop offset="0%" stop-color="${color}" stop-opacity="0.38"/>
        <stop offset="100%" stop-color="${color}" stop-opacity="0.02"/>
      </linearGradient></defs>
      <path d="${area}" fill="url(#sg)"/>
      <path d="${line}" fill="none" stroke="${color}" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>
    </svg>`;
  }

  function renderUsage(d) {
    const rate = d.liveRate || {};
    const token = d.tokens || {};
    const sys = d.system || {};
    const turns = d.turns || [];
    const scope = state.selectedProvider;
    const provs = (rate.providers || []);
    const allProvs = ['codex', 'agy', 'grok', 'claude'];
    const scopedProv = scope ? provs.find(p => p.providerId === scope) : null;
    const heroRate = scope
      ? (scopedProv ? scopedProv.windowTokS : 0)
      : (rate.totalTokS ?? 0);
    const hasRate = scope ? (scopedProv && scopedProv.windowTokS > 0) : (rate.totalTokS != null);
    const genCount = scope ? (scopedProv?.generating ?? 0) : (rate.generatingCount ?? 0);
    const toolCount = scope ? (scopedProv?.tools ?? 0) : (rate.toolsCount ?? 0);
    const accent = scope ? (PROV_COLORS[scope] || '#5bd4aa') : '#5bd4aa';

    // Period breakdown
    const periodRows = (token.periods && token.periods[state.period]) || [];
    const scopedPeriodRows = scope ? periodRows.filter(r => r.providerId === scope) : periodRows;
    const periodTotal = scopedPeriodRows.reduce((s, r) => s + (r.tokens || 0), 0);
    const periodIn = scopedPeriodRows.reduce((s, r) => s + (r.inputTokens || 0), 0);
    const periodCache = scopedPeriodRows.reduce((s, r) => s + (r.cacheReadTokens || 0), 0);
    const periodHit = periodIn > 0 ? (periodCache / periodIn * 100) : null;

    // Heatmap 84d
    const hDays = token.heatmap84d || [];
    const hVals = hDays.map(day => scope ? ((day.byProvider && day.byProvider[scope]) || 0) : (day.total || 0));
    const hMax = Math.max(1, ...hVals);
    const hSum = hVals.reduce((a, b) => a + b, 0);
    const hCells = hDays.map((day, idx) => {
      const v = hVals[idx];
      const level = v <= 0 ? 0 : Math.min(4, Math.ceil(Math.sqrt(v / hMax) * 4));
      const alpha = [0.06, 0.25, 0.48, 0.74, 1.0][level];
      const bg = level === 0 ? 'var(--tray)' : accent;
      const op = level === 0 ? 1 : alpha;
      return `<div class="hcell" style="background:${bg};opacity:${op}" data-hdate="${esc(day.date)}" data-hval="${v}"></div>`;
    }).join('');

    // Filtered sessions
    const q = state.search.trim().toLowerCase();
    const filteredTurns = turns.filter(turn => {
      if (scope && turn.providerId !== scope) return false;
      if (q) {
        const hay = `${turn.title || ''} ${turn.model || ''} ${turn.projectName || ''} ${turn.instanceLabel || ''}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });

    const sessionHtml = filteredTurns.length === 0
      ? `<div class="muted" style="text-align:center;padding:28px 0">${t('暂无匹配会话', 'No matching sessions')}</div>`
      : filteredTurns.slice(0, 40).map(turn => {
          const pcol = PROV_COLORS[turn.providerId] || '#5bd4aa';
          const phaseCls = turn.phase === 'generating' ? 'gen' : turn.phase === 'tools' ? 'tools' : '';
          const phaseTxt = turn.phase === 'generating' ? t('生成中', 'Gen')
            : turn.phase === 'tools' ? t('工具中', 'Tools')
            : turn.phase === 'completed' ? t('完成', 'Done')
            : turn.phase === 'interrupted' ? t('中断', 'Abort')
            : t('空闲', 'Idle');
          const primarySpd = turn.lastResponseTokS != null
            ? `${turn.lastResponseTokS.toFixed(1)} tok/s`
            : (turn.turnAvgTokS != null ? `${turn.turnAvgTokS.toFixed(1)} tok/s` : '—');
          const subSpd = turn.windowTokS > 0.05
            ? `${t('30s贡献', '30s')} ${turn.windowTokS.toFixed(1)}`
            : (turn.turnAvgTokS != null && turn.lastResponseTokS != null
                ? `${t('整轮', 'Turn')} ${turn.turnAvgTokS.toFixed(1)}`
                : '');
          const tot = (turn.inputTokens || 0) + (turn.outputTokens || 0);
          return `<div class="sess-row">
            <div class="sess-top">
              <span class="badge"><span class="dot" style="background:${pcol}"></span> ${esc(turn.instanceLabel)}</span>
              <span class="badge ${phaseCls}">${phaseTxt}</span>
              <span class="sess-title" title="${esc(turn.title || turn.projectName || turn.sessionId)}">${esc(turn.title || turn.projectName || turn.sessionId.slice(0, 12))}</span>
              <div class="speed-col">
                <div class="speed-main">${primarySpd}</div>
                ${subSpd ? `<div class="speed-sub">${subSpd}</div>` : ''}
              </div>
            </div>
            <div class="sess-bot muted" style="font-size:10.5px">
              <span>${esc(turn.model || '—')}${turn.effort ? ' · ' + esc(turn.effort) : ''}</span>
              <span>${tot > 0 ? fmtTok(tot) : ''}${turn.cacheHitPercent != null ? ' · ' + t('缓存', 'Cache') + ' ' + turn.cacheHitPercent.toFixed(0) + '%' : ''}</span>
            </div>
          </div>`;
        }).join('');

    const rateBarSegs = provs.filter(p => p.windowTokS > 0).map(p =>
      `<div class="bar-seg" style="width:${p.sharePercent.toFixed(1)}%;background:${PROV_COLORS[p.providerId] || '#5bd4aa'}"></div>`
    ).join('');
    const rateLegend = provs.filter(p => p.windowTokS > 0).map(p =>
      `<span class="legend-item"><span class="dot" style="background:${PROV_COLORS[p.providerId] || '#5bd4aa'}"></span>${esc(p.displayName)} ${p.windowTokS.toFixed(1)} (${p.sharePercent.toFixed(0)}%)</span>`
    ).join('');

    return `
      <div class="topbar">
        <span class="status-dot" style="background:${accent};box-shadow:0 0 8px ${accent}"></span>
        <span class="title">${t('实时吞吐与用量', 'Live Throughput & Usage')}</span>
        <div class="pills">
          <button class="pill ${scope === '' ? 'active' : ''}" data-scope="">${t('全部', 'All')}</button>
          ${allProvs.map(id => `<button class="pill ${scope === id ? 'active' : ''}" data-scope="${id}"><span class="dot" style="background:${PROV_COLORS[id]}"></span>${PROV_NAMES[id]}</button>`).join('')}
        </div>
        <div class="spacer"></div>
        <button class="icon-btn" data-nav="quota">${t('额度', 'Quota')}</button>
        <button class="icon-btn" data-nav="router">Router</button>
        <button class="icon-btn" data-nav="settings">${t('设置', 'Settings')}</button>
        <button class="icon-btn ${state.light ? 'active' : ''}" data-act="toggleTheme" title="${t('切换浅色/深色', 'Toggle theme')}">${state.light ? '☀' : '☾'}</button>
        <button class="icon-btn ${state.pinned ? 'active' : ''}" data-act="togglePin" title="${t('固定/取消固定窗口', 'Pin/unpin window')}">${state.pinned ? t('已固定', 'Pinned') : t('固定', 'Pin')}</button>
        <button class="close-btn" data-act="hide" title="${t('关闭 (Esc)', 'Close (Esc)')}">✕</button>
      </div>
      <div class="body-grid">
        <div class="col">
          <div class="card">
            <div class="card-head">
              <span class="card-title">${scope ? PROV_NAMES[scope] + ' ' : ''}${t('30秒真实总吞吐', '30s True Throughput')}</span>
              <span class="card-sub">${t('剔除工具耗时 · 滑动窗口', 'LLM only · Sliding window')}</span>
            </div>
            <div class="hero-row">
              <div><span class="hero-num">${hasRate ? heroRate.toFixed(1) : '—'}</span><span class="hero-unit">tok/s</span></div>
              <span class="card-sub">${t('累计', 'Total')} <b style="color:var(--hero)">${fmtTok(token.allTimeTotal)}</b></span>
            </div>
            <div class="spark-wrap">${renderSparkline(rate.sparkline60s, accent)}</div>
            <div class="bar-rail">${rateBarSegs}</div>
            ${rateLegend ? `<div class="legend">${rateLegend}</div>` : `<div class="card-sub">${t('当前 30s 内无已完成模型输出', 'No model output in last 30s')}</div>`}
          </div>

          <div class="split-strip">
            <div class="split-cell"><span><span class="dot" style="background:var(--accent)"></span> ${t('生成中', 'Generating')}</span><span class="val">${genCount}</span></div>
            <div class="split-cell"><span><span class="dot" style="background:var(--purple)"></span> ${t('工具中', 'Tools')}</span><span class="val">${toolCount}</span></div>
          </div>

          <div class="card" style="flex:1">
            <div class="card-head">
              <span class="card-title">${t('12周用量活动', '12-Week Activity')}</span>
              <div class="pills">
                ${[['today', t('本日', 'Day')], ['week', t('本周', 'Wk')], ['30d', '30d'], ['all', t('总量', 'All')]].map(([k, lbl]) =>
                  `<button class="pill ${state.period === k ? 'active' : ''}" data-period="${k}">${lbl}</button>`
                ).join('')}
              </div>
            </div>
            <div class="heatmap">${hCells}</div>
            <div class="heat-tip">${esc(state.heatHover) || `${t('日均', 'Day avg')} ${fmtTok(Math.round(hSum / 84))} · ${t('周均', 'Wk avg')} ${fmtTok(Math.round(hSum / 12))}`}</div>
            <div class="split-strip">
              <div class="split-cell"><span class="muted">${t('周期合计', 'Period')}</span><span class="val">${fmtTok(periodTotal)}</span></div>
              <div class="split-cell"><span class="muted">${t('缓存命中', 'Cache')}</span><span class="val accent">${periodHit != null ? periodHit.toFixed(1) + '%' : '—'}</span></div>
            </div>
          </div>

          <div class="card">
            <div class="card-head">
              <span class="card-title">${t('本机资源与网络', 'System & Network')}</span>
              <span class="card-sub">CPU ${sys.cpuPercent != null ? sys.cpuPercent.toFixed(0) + '%' : '—'} · RAM ${sys.memoryPercent != null ? sys.memoryPercent.toFixed(0) + '%' : '—'}</span>
            </div>
            <div class="card-head" style="font-size:11px">
              <span style="color:#67b8f7">↓ ${fmtBytes(sys.netRxBps)}/s</span>
              <span style="color:#a796f8">↑ ${fmtBytes(sys.netTxBps)}/s</span>
              <span class="muted">${t('总计', 'Tot')} ${fmtBytes((sys.netTotalRxBytes || 0) + (sys.netTotalTxBytes || 0))}</span>
            </div>
          </div>
        </div>

        <div class="col">
          <div class="card sessions-card">
            <div class="card-head">
              <span class="card-title">${t('活跃与近期会话', 'Active & Recent Chats')} (${filteredTurns.length})</span>
              <span class="card-sub">${t('主值=末次纯模型速 · 副值=30s贡献', 'Main=Last LLM · Sub=30s share')}</span>
            </div>
            <input class="search-input" id="sessSearch" placeholder="${t('按标题 / 模型 / 项目筛选...', 'Filter by title / model / project...')}" value="${esc(state.search)}">
            <div class="sess-list">${sessionHtml}</div>
          </div>
        </div>
      </div>`;
  }

  function renderQuota(d) {
    const cards = (d.quota && d.quota.cards) || [];
    return `
      <div class="topbar">
        <span class="status-dot"></span>
        <span class="title">${t('账号额度总览', 'Account Quotas')} (${cards.length})</span>
        <div class="spacer"></div>
        <button class="btn" data-act="refreshQuota">${t('立即刷新', 'Refresh')}</button>
        <button class="btn" data-act="syncCockpit">${t('同步 Cockpit', 'Sync Cockpit')}</button>
        <button class="icon-btn" data-nav="usage">${t('吞吐', 'Usage')}</button>
        <button class="icon-btn" data-nav="router">Router</button>
        <button class="icon-btn" data-nav="settings">${t('设置', 'Settings')}</button>
        <button class="close-btn" data-act="hide" title="${t('关闭 (Esc)', 'Close (Esc)')}">✕</button>
      </div>
      <div class="body-scroll">
        <div class="cards-grid">
          ${cards.length === 0 ? `<div class="muted">${t('未检测到已登录的账号额度', 'No signed-in quota accounts found')}</div>` : cards.map(c => `
            <div class="card">
              <div class="card-head">
                <span><span class="dot" style="background:${esc(c.accent)}"></span> <b style="color:var(--hero)">${esc(c.label)}</b> ${c.badge ? `<span class="badge">${esc(c.badge)}</span>` : ''}</span>
                <span class="card-sub">${esc(c.accountHint || c.source)}</span>
              </div>
              ${c.balanceText ? `<div class="hero-num" style="font-size:20px">${esc(c.balanceText)}</div>` : ''}
              ${c.error ? `<div class="danger" style="font-size:11px">${esc(c.error)}</div>` : ''}
              ${(c.windows || []).map(w => {
                const rem = w.unlimited ? 100 : (w.usedPercent != null ? Math.max(0, Math.min(100, 100 - w.usedPercent)) : null);
                const col = rem == null ? '#64748b' : rem <= 10 ? '#f87171' : rem <= 30 ? '#e8b95c' : c.accent;
                return `<div>
                  <div class="card-head" style="font-size:11px">
                    <span>${esc(w.label)}</span>
                    <span><b>${w.unlimited ? '∞' : (rem != null ? rem.toFixed(0) + '%' : '—')}</b> <span class="muted">· ${fmtReset(w.resetsAt)}</span></span>
                  </div>
                  <div class="prog-track"><div class="prog-fill" style="width:${rem ?? 0}%;background:${col}"></div></div>
                </div>`;
              }).join('')}
            </div>`).join('')}
        </div>
      </div>`;
  }

  function renderRouter(d) {
    const r = d.router || {};
    const v = r.verifyOverview || {};
    const slots = v.slots || [];
    const vQueue = v.queued || [];
    const vRecent = v.recent || [];
    const projs = r.projects || [];
    const q = state.routerSearch.trim().toLowerCase();
    const filteredRecent = vRecent.filter(it => {
      if (!q) return true;
      return JSON.stringify(it).toLowerCase().includes(q);
    });
    return `
      <div class="topbar">
        <span class="status-dot" style="background:${r.available ? (r.state === 'running' ? '#5bd4aa' : '#60a5fa') : '#f87171'}"></span>
        <span class="title">Router · ${r.available ? esc(r.state) : t('未连接', 'Offline')}</span>
        <span class="badge">${t('排队', 'Queued')} ${r.queuedCount ?? 0}</span>
        <span class="badge">${t('运行', 'Running')} ${r.runningCount ?? 0}</span>
        <div class="spacer"></div>
        <button class="icon-btn" data-nav="usage">${t('吞吐', 'Usage')}</button>
        <button class="icon-btn" data-nav="quota">${t('额度', 'Quota')}</button>
        <button class="icon-btn" data-nav="settings">${t('设置', 'Settings')}</button>
        <button class="close-btn" data-act="hide" title="${t('关闭 (Esc)', 'Close (Esc)')}">✕</button>
      </div>
      <div class="body-scroll">
        <div class="card">
          <div class="card-head">
            <span class="card-title">${t('验证槽位池', 'Verify Slots')} (${slots.length})</span>
            <span class="card-sub">${projs.length} ${t('个已注册项目', 'projects')}</span>
          </div>
          <div class="cards-grid">
            ${slots.map(s => `<div class="card" style="background:var(--tile);padding:7px 9px">
              <div class="card-head">
                <b>${esc(s.displayLabel || s.slotId)}</b>
                <span class="badge ${s.state === 'running' || s.state === 'verifying' ? 'gen' : ''}">${esc(s.state || 'idle')}</span>
              </div>
              <div class="card-sub">${esc(s.editorMode || '')} · cs:${s.loadedChangeset ?? '—'} · pending:${s.pendingCount ?? 0}</div>
            </div>`).join('') || `<div class="muted">${t('无验证槽位或服务离线', 'No slots or daemon offline')}</div>`}
          </div>
        </div>
        ${vQueue.length ? `<div class="card">
          <div class="card-title">${t('等待队列', 'Waiting Queue')} (${vQueue.length})</div>
          <table><thead><tr><th>${t('优先级', 'Prio')}</th><th>${t('分支/目标', 'Target')}</th><th>${t('任务', 'Task')}</th><th>${t('阶段/类型', 'Kind')}</th></tr></thead>
          <tbody>${vQueue.slice(0, 20).map(item => `<tr>
            <td>${esc(item.priority ?? '')}</td><td>${esc(item.repoBranchKey || item.target || item.project || '')}</td>
            <td>${esc(item.displayName || item.task || item.sourceTaskId || '')}</td><td class="muted">${esc(item.verifyKind || item.reasonCode || item.reason || item.phase || '')}</td>
          </tr>`).join('')}</tbody></table>
        </div>` : ''}
        <div class="card">
          <div class="card-head">
            <span class="card-title">${t('近期记录', 'Recent Runs')} (${filteredRecent.length})</span>
            <input class="search-input" id="routerSearch" style="width:200px" placeholder="${t('搜索历史记录...', 'Search history...')}" value="${esc(state.routerSearch)}">
          </div>
          <table><thead><tr><th>${t('结果', 'Outcome')}</th><th>${t('任务', 'Task')}</th><th>${t('槽位', 'Slot')}</th><th>${t('耗时', 'Dur')}</th></tr></thead>
          <tbody>${filteredRecent.slice(0, 30).map((it, idx) => {
            const dur = it.executionSeconds != null ? Number(it.executionSeconds)
              : (it.finishedAt && it.startedAt ? (Number(it.finishedAt) - Number(it.startedAt)) : null);
            return `<tr style="cursor:pointer" data-rjson="${idx}">
            <td><span class="badge ${it.outcome === 'completed' || it.outcome === 'success' ? 'gen' : ''}">${esc(it.outcome || it.status || '')}</span></td>
            <td>${esc(it.displayName || it.task || it.id || '')}</td>
            <td class="muted">${esc(it.slotLabel || it.slotId || '')}</td>
            <td class="muted">${dur != null && isFinite(dur) && dur >= 0 ? dur.toFixed(1) + 's' : '—'}</td>
          </tr>`;
          }).join('') || `<tr><td colspan="4" class="muted">${t('暂无记录', 'No records')}</td></tr>`}</tbody></table>
        </div>
      </div>`;
  }

  function renderSettings(d) {
    const s = d.settings || {};
    const mods = d.modules || [];
    return `
      <div class="topbar">
        <span class="status-dot"></span>
        <span class="title">${t('设置与模块管理', 'Settings & Modules')}</span>
        <div class="spacer"></div>
        <button class="icon-btn" data-nav="usage">${t('吞吐', 'Usage')}</button>
        <button class="icon-btn" data-nav="quota">${t('额度', 'Quota')}</button>
        <button class="icon-btn" data-nav="router">Router</button>
        <button class="close-btn" data-act="hide" title="${t('关闭 (Esc)', 'Close (Esc)')}">✕</button>
      </div>
      <div class="body-scroll">
        <div class="card">
          <div class="card-title">${t('常规设置', 'General')}</div>
          <div class="setting-row"><span>${t('界面语言', 'Language')}</span>
            <select data-set="locale"><option value="zh-CN" ${s.locale !== 'en-US' ? 'selected' : ''}>简体中文</option><option value="en-US" ${s.locale === 'en-US' ? 'selected' : ''}>English</option></select></div>
          <div class="setting-row"><span>${t('刷新间隔（分钟）', 'Refresh interval (min)')}</span>
            <input type="number" min="1" max="60" value="${s.refreshMinutes ?? 5}" data-set="refreshMinutes" style="width:70px"></div>
          <div class="setting-row"><span>${t('嵌入任务栏', 'Embed in taskbar')}</span>
            <input type="checkbox" ${s.embedInTaskbar ? 'checked' : ''} data-set-bool="embedInTaskbar"></div>
          <div class="setting-row"><span>${t('开机自动启动', 'Launch at login')}</span>
            <input type="checkbox" ${s.openAtLogin ? 'checked' : ''} data-set-bool="openAtLogin"></div>
          <div class="setting-row"><span>${t('任务栏环窗口模式', 'Dock ring window mode')}</span>
            <select data-set="dockRingWindowMode">
              <option value="smart" ${s.dockRingWindowMode === 'smart' ? 'selected' : ''}>Smart</option>
              <option value="5h" ${s.dockRingWindowMode === '5h' ? 'selected' : ''}>5h</option>
              <option value="7d" ${s.dockRingWindowMode === '7d' ? 'selected' : ''}>7d</option>
            </select></div>
        </div>
        <div class="card">
          <div class="card-head">
            <span class="card-title">${t('数据模块与账号同步', 'Modules & Account Sync')}</span>
            <button class="btn primary" data-act="syncCockpit">${t('同步本机 Cockpit 账号', 'Sync local Cockpit accounts')}</button>
          </div>
          ${mods.map(m => `<div class="setting-row">
            <div><b>${esc(m.displayName)}</b> <span class="muted" style="font-size:10px">${esc(m.id)}</span></div>
            <input type="checkbox" ${m.enabled ? 'checked' : ''} data-mod="${esc(m.id)}">
          </div>`).join('')}
        </div>
        <div class="card">
          <div class="card-head">
            <span class="card-title">${t('关于', 'About')}</span>
            <span class="card-sub">ZGSTokenBar v${esc(d.version || '3.0.0')} · Rust + Win32/D2D + WebView2</span>
          </div>
          <div class="card-head">
            <span class="card-sub">${esc(d.dataDirectory || '')}</span>
            <button class="btn" data-act="quitApp">${t('退出应用', 'Quit')}</button>
          </div>
        </div>
      </div>`;
  }

  function render() {
    document.body.className = state.light ? 'light' : 'dark';
    const d = state.data || {};
    let html = state.view === 'quota' ? renderQuota(d)
      : state.view === 'router' ? renderRouter(d)
      : state.view === 'settings' ? renderSettings(d)
      : renderUsage(d);
    if (state.modalJson != null) {
      html += `<div class="modal-bg" data-act="closeModal"><div class="modal" onclick="event.stopPropagation()">
        <div class="card-head"><b>JSON Detail</b><button class="icon-btn" data-act="closeModal">✕</button></div>
        <pre>${esc(state.modalJson)}</pre>
      </div></div>`;
    }
    const root = document.getElementById('app');
    const activeId = document.activeElement?.id;
    const selStart = document.activeElement?.selectionStart;
    root.innerHTML = html;
    if (activeId && document.getElementById(activeId)) {
      const el = document.getElementById(activeId);
      el.focus();
      if (typeof selStart === 'number') el.setSelectionRange(selStart, selStart);
    }
  }

  document.addEventListener('click', e => {
    const el = e.target.closest('[data-scope],[data-period],[data-nav],[data-act],[data-rjson]');
    if (!el) return;
    if (el.dataset.scope !== undefined) {
      state.selectedProvider = el.dataset.scope;
      post('setPref', { key: 'usageSelectedProvider', value: state.selectedProvider });
      render();
    } else if (el.dataset.period) {
      state.period = el.dataset.period;
      post('setPref', { key: 'usageBreakdownPeriod', value: state.period });
      render();
    } else if (el.dataset.nav) {
      state.view = el.dataset.nav;
      post('navigate', { view: state.view });
      render();
    } else if (el.dataset.rjson !== undefined) {
      const rec = state.data?.router?.verifyOverview?.recent?.[Number(el.dataset.rjson)];
      if (rec) { state.modalJson = JSON.stringify(rec, null, 2); render(); }
    } else if (el.dataset.act) {
      const a = el.dataset.act;
      if (a === 'toggleTheme') { state.light = !state.light; post('setPref', { key: 'usageBoardLightTheme', value: state.light }); render(); }
      else if (a === 'togglePin') { state.pinned = !state.pinned; post('setPinned', { pinned: state.pinned }); render(); }
      else if (a === 'closeModal') { state.modalJson = null; render(); }
      else post(a);
    }
  });

  document.addEventListener('mouseover', e => {
    const hc = e.target.closest('.hcell');
    if (hc) {
      state.heatHover = `${hc.dataset.hdate} · ${fmtTok(Number(hc.dataset.hval))} tokens`;
      const tip = document.querySelector('.heat-tip');
      if (tip) tip.textContent = state.heatHover;
    }
  });

  document.addEventListener('input', e => {
    if (e.target.id === 'sessSearch') { state.search = e.target.value; render(); }
    if (e.target.id === 'routerSearch') { state.routerSearch = e.target.value; render(); }
  });

  document.addEventListener('change', e => {
    const t = e.target;
    if (t.dataset.set) {
      const v = t.type === 'number' ? Number(t.value) : t.value;
      post('setSetting', { key: t.dataset.set, value: v });
    } else if (t.dataset.setBool) {
      post('setSetting', { key: t.dataset.setBool, value: t.checked });
    } else if (t.dataset.mod) {
      post('setModule', { id: t.dataset.mod, enabled: t.checked });
    }
  });

  document.addEventListener('keydown', e => {
    if (e.key === 'Escape') {
      if (state.modalJson != null) { state.modalJson = null; render(); }
      else post('hide');
    }
  });

  window.__ZGS_UPDATE__ = payload => {
    state.data = payload;
    if (payload.view) state.view = payload.view;
    if (typeof payload.pinned === 'boolean') state.pinned = payload.pinned;
    if (payload.settings) {
      state.locale = payload.settings.locale || 'zh-CN';
      state.light = !!payload.settings.usageBoardLightTheme;
      if (payload.settings.usageBreakdownPeriod) state.period = payload.settings.usageBreakdownPeriod;
    }
    render();
  };

  render();
  post('ready');
})();
