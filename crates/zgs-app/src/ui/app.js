(() => {
  const DEFAULT_ACCENT = '#7aa2f7';
  const PROV_COLORS = {
    codex: '#45bfa3', agy: '#739df5', antigravity: '#739df5',
    grok: '#94c5ff', claude: '#e29578', copilot: '#a78bfa',
    cursor: '#5eead4', deepseek: '#60a5fa',
    opencode: '#818cf8', xai: '#cbd5e1', openrouter: '#c084fc'
  };
  const PROV_NAMES = {
    codex: 'Codex', agy: 'AGY', antigravity: 'AGY',
    grok: 'Grok', claude: 'Claude', copilot: 'Copilot',
    cursor: 'Cursor', deepseek: 'DeepSeek',
    opencode: 'OpenCode', xai: 'xAI', openrouter: 'OpenRouter'
  };
  const BLOCK_LABELS_ZH = { accounts: '额度环', router: 'Router', system: '系统指标', rate: '实时吞吐' };
  const BLOCK_LABELS_EN = { accounts: 'Rings', router: 'Router', system: 'System', rate: 'Rate' };
  const CODEX_TIERS = [['pro', 'Pro'], ['plus', 'Plus'], ['free', 'Free'], ['other', 'Other']];
  const AGY_TIERS = [['ultra', 'Ultra'], ['pro', 'Pro'], ['free', 'Free'], ['other', 'Other']];
  const RING_OVERRIDE_PROVS = [
    ['codex', 'Codex'],
    ['claude', 'Claude'],
    ['antigravity', 'Antigravity'],
    ['grok', 'Grok'],
  ];

  const S = {
    initialized: false,
    version: '3.0.0',
    dataDirectory: '',
    view: 'usage',
    mountedView: '',
    pinned: false,
    locale: 'zh-CN',
    light: false,
    noAnim: false,
    selectedProvider: '',
    period: 'week',
    grain: 'daily',
    search: '',
    modelFilter: '',
    expandedTurnKey: '',
    quotaFilter: 'all',
    strategyExpanded: false,
    forecastExpanded: false,
    routerScope: 'today',
    routerProject: 'all',
    routerSlot: '',
    routerSearch: '',
    routerHistoryMode: false,
    routerCategory: 'all',
    routerOutcome: 'all',
    routerOffset: 0,
    routerConfirm: null,
    subEdit: null,
    confirmRemoveId: '',
    modalRecord: null,
    modalJson: null,
    copyStatus: '',
    toast: null,
    toastTimer: 0,
    lastOpId: 0,
    revs: {},
    parts: {
      live: null,
      ledger: null,
      quota: null,
      router: null,
      settings: null,
      accounts: null,
      operation: null,
    },
    dirty: new Set(),
    rafId: 0,
  };

  function post(action, payload = {}) {
    if (window.chrome && window.chrome.webview) {
      window.chrome.webview.postMessage({ action, ...payload });
    }
  }

  function zh() { return (S.locale || 'zh-CN').toLowerCase().startsWith('zh'); }
  function t(c, e) { return zh() ? c : e; }
  function esc(s) {
    return String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  }
  const fmt1dp = (v) => {
    const n = Number(v);
    if (!Number.isFinite(n) || n <= 0) return '0.0';
    // Matches Rust's `(v * 10.0).round() / 10.0` half-away-from-zero quantization identically
    // on binary half-value boundaries such as 2.55 and 2.35.
    return (Math.round(n * 10) / 10).toFixed(1);
  };
  const fmtHeroRate = (v) => {
    const n = Number(v);
    if (!Number.isFinite(n) || n <= 0) return '0.0';
    return n >= 100 ? n.toFixed(0) : fmt1dp(n);
  };
  const fmtQuotaPct = (v) => {
    const n = Number(v);
    if (!Number.isFinite(n)) return '—';
    const r1 = Math.round(n * 10) / 10;
    return Math.abs(r1 - Math.round(r1)) < 1e-4 ? `${Math.round(r1)}%` : `${r1.toFixed(1)}%`;
  };
  const fmtCreditsBalance = (v) => {
    const n = Number(v);
    if (!Number.isFinite(n)) return null;
    return n.toFixed(2).replace(/\.?0+$/, '');
  };
  function fmtTok(n) {
    if (n == null || !isFinite(n)) return '—';
    const a = Math.abs(n);
    if (a >= 1e12) return (n / 1e12).toFixed(2) + 'T';
    if (a >= 1e9) return (n / 1e9).toFixed(2) + 'B';
    if (a >= 1e6) return (n / 1e6).toFixed(2) + 'M';
    if (a >= 1e3) return (n / 1e3).toFixed(1) + 'K';
    return String(Math.round(n));
  }
  function fmtUsd(v, partial = false) {
    if (v == null || !isFinite(v) || v <= 0.004) return partial ? t('未定价', 'Unpriced') : '—';
    const suf = partial ? '+' : '';
    if (v >= 10000) return `$${(v / 1000).toFixed(1)}K${suf}`;
    if (v >= 1000) return `$${Math.round(v).toLocaleString('en-US')}${suf}`;
    if (v >= 100) return `$${v.toFixed(0)}${suf}`;
    return `$${v.toFixed(2)}${suf}`;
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
  function quotaBenefitBadges(card, todayLocalDate = null) {
    const badges = [];
    const add = (text, css = '') => badges.push(`<span class="badge ${css}">${esc(text)}</span>`);
    const date = iso => {
      const d = new Date(iso);
      return Number.isFinite(d.getTime()) ? `${d.getFullYear()}/${fmtLocalShort(iso).replace('-', '/')}` : '—';
    };
    const dayOnly = iso => {
      const d = new Date(iso);
      if (!Number.isFinite(d.getTime())) return '—';
      return `${d.getFullYear()}/${String(d.getMonth() + 1).padStart(2, '0')}/${String(d.getDate()).padStart(2, '0')}`;
    };
    const localDay = todayLocalDate || localDateStr();
    if (card.accountTodayTokens != null && Number.isFinite(card.accountTodayTokens) && card.accountTodayTokens >= 0
      && card.accountTodaySource === 'local-jsonl'
      && card.accountTodayDate === localDay) {
      add(`${t('本账号今日', 'Account today')} ${fmtTok(card.accountTodayTokens)} tok`, 'ok');
    }
    const until = card.subscriptionActiveUntil;
    const benefits = card.benefits || {};
    if (until && Number.isFinite(Date.parse(until))) {
      const expired = Date.parse(until) <= Date.now();
      const isManual = benefits.subscriptionSource === 'manual';
      const isMail = benefits.subscriptionSource === 'mail-sync';
      const cycle = benefits.subscriptionRenewCycle || 'none';
      const willRenew = benefits.subscriptionWillRenew;
      if (expired) {
        const suffix = isMail ? t(' · 邮件同步', ' · mail sync')
          : isManual ? t(' · 手动', ' · manual') : '';
        add(`${t('订阅已到期', 'Expired')} ${dayOnly(until)}${suffix}`, 'danger');
      } else if (isManual || isMail) {
        const cycleLbl = (cycle === 'monthly' || cycle === 'yearly') ? t('续费', 'Renews') : t('订阅至', 'Valid until');
        const tag = isMail
          ? (cycle === 'monthly' ? t(' · 邮件按月', ' · mail monthly')
            : cycle === 'yearly' ? t(' · 邮件按年', ' · mail yearly')
            : t(' · 邮件同步', ' · mail sync'))
          : (cycle === 'monthly' ? t(' · 手动按月', ' · manual monthly')
            : cycle === 'yearly' ? t(' · 手动按年', ' · manual yearly')
            : t(' · 手动', ' · manual'));
        add(`${cycleLbl} ${dayOnly(until)}${tag}`, '');
      } else {
        const base = willRenew === false ? t('到期', 'Ends')
          : willRenew === true ? t('续费', 'Renews')
          : t('订阅有效至', 'Valid until');
        const tag = willRenew === false ? t(' · 不续费', ' · no renew') : '';
        add(`${base} ${dayOnly(until)}${tag}`, '');
      }
    }
    if (benefits.billingEnd) {
      const span = benefits.billingStart ? `${date(benefits.billingStart)} – ` : '';
      add(`${t('计费周期', 'Billing cycle')} ${span}${date(benefits.billingEnd)}`);
    }
    if (card.provider === 'codex' || !card.balanceText) {
      const amount = benefits.creditsUnlimited ? t('不限', 'Unlimited')
        : Number.isFinite(card.creditsBalance) ? fmtCreditsBalance(card.creditsBalance)
        : benefits.hasCredits === true ? t('可用', 'Available') : benefits.hasCredits === false ? '0' : null;
      if (amount != null) add(`${t('积分', 'Credits')} ${amount}`, 'gen');
    }
    const resets = card.resetCards;
    if (resets && Number.isFinite(resets.availableCount)) {
      const parts = [t(`重置卡 ${resets.availableCount} 张`, `Reset cards ${resets.availableCount}`)];
      if (resets.applicableCount != null) parts.push(t(`主额度可用 ${resets.applicableCount} 张`, `Applicable ${resets.applicableCount}`));
      const expMs = resets.nextExpiry ? Date.parse(resets.nextExpiry) : NaN;
      const cardExpired = resets.availableCount > 0 && Number.isFinite(expMs) && expMs <= Date.now();
      if (resets.availableCount > 0 && resets.nextExpiry) {
        parts.push(cardExpired ? t('待刷新', 'Refresh') : `${t('到期', 'Exp.')} ${date(resets.nextExpiry)}`);
      }
      add(parts.join(' · '), resets.availableCount > 0 && !cardExpired ? 'gen' : '');
    }
    return badges;
  }

  function fmtLocalShort(iso) {
    if (!iso) return '';
    const d = new Date(iso);
    if (isNaN(d.getTime())) return '';
    const mm = String(d.getMonth() + 1).padStart(2, '0');
    const dd = String(d.getDate()).padStart(2, '0');
    const hh = String(d.getHours()).padStart(2, '0');
    const mi = String(d.getMinutes()).padStart(2, '0');
    return `${mm}-${dd} ${hh}:${mi}`;
  }
  function localTzLabel() {
    const offMin = -new Date().getTimezoneOffset();
    if (offMin === 480) return zh() ? '北京时间' : 'UTC+8';
    const sign = offMin >= 0 ? '+' : '-';
    const abs = Math.abs(offMin);
    const h = Math.floor(abs / 60);
    const m = abs % 60;
    const utc = abs === 0 ? 'UTC' : (m ? `UTC${sign}${h}:${String(m).padStart(2, '0')}` : `UTC${sign}${h}`);
    return zh() ? `本地时间(${utc})` : utc;
  }
  function fmtDur(secs) {
    if (secs == null || !isFinite(secs) || secs < 0) return '—';
    const s = Math.floor(secs);
    if (s < 60) return `${s}s`;
    if (s < 3600) return `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, '0')}s`;
    return `${Math.floor(s / 3600)}h ${String(Math.floor((s % 3600) / 60)).padStart(2, '0')}m`;
  }
  function fmtSlotDur(secs) {
    if (secs == null || !isFinite(secs) || secs <= 0) return '0s';
    if (secs < 10) return `${secs.toFixed(1).replace(/\.0$/, '')}s`;
    const r = Math.round(secs);
    if (r < 60) return `${r}s`;
    if (r < 3600) {
      const m = Math.floor(r / 60), rem = r % 60;
      return rem > 0 ? `${m}m${rem}s` : `${m}m`;
    }
    const mins = Math.round(secs / 60);
    return mins % 60 === 0 ? `${Math.floor(mins / 60)}h` : `${Math.floor(mins / 60)}h${mins % 60}m`;
  }
  function summarizeRouterDays(days, scope, todayDate) {
    const isToday = (scope || 'today') === 'today';
    let total = 0, completed = 0, failed = 0, cancelled = 0;
    let dispatched = 0, measured = 0, occupied = 0, editor = 0, cleanupRaw = 0, overhead = 0, nonEd = 0, unmeasRaw = 0, zeroCli = 0;
    let activeDays = 0;
    for (const d of (days || [])) {
      if (!d || !d.date) continue;
      if (isToday && d.date !== todayDate) continue;
      if ((Number(d.total) || 0) > 0 || (Number(d.occupiedSeconds) || 0) > 0) activeDays++;
      total += Number(d.total) || 0;
      completed += Number(d.completed) || 0;
      failed += Number(d.failed) || 0;
      cancelled += Number(d.cancelled) || 0;
      dispatched += Number(d.dispatchedCount) || 0;
      measured += Number(d.measuredCount) || 0;
      occupied += Math.max(0, Number(d.occupiedSeconds) || 0);
      editor += Math.max(0, Number(d.editorActiveSeconds) || 0);
      cleanupRaw += Math.max(0, Number(d.cleanupSeconds) || 0);
      overhead += Math.max(0, Number(d.routerOverheadSeconds) || 0);
      nonEd += Math.max(0, Number(d.nonEditorScriptSeconds) || 0);
      unmeasRaw += Math.max(0, Number(d.unmeasuredSeconds) || 0);
      zeroCli += Number(d.zeroEditorScriptCount) || 0;
    }
    const cleanup = Math.min(cleanupRaw, overhead);
    const other = Math.max(0, overhead - cleanup) + nonEd;
    const known = editor + cleanup + other;
    const unmeasured = Math.max(unmeasRaw, Math.max(0, occupied - known));
    const avg = dispatched > 0 && occupied > 0 ? occupied / dispatched : null;
    return {
      isToday, activeDays, total, completed, failed, cancelled,
      dispatched, measured, occupied, avg, editor, cleanup, other, unmeasured, zeroCli,
    };
  }
  function toEpochMs(ts) {
    if (ts == null || ts === '') return null;
    if (typeof ts === 'number') {
      if (!Number.isFinite(ts)) return null;
      return Math.round(ts > 1e12 ? ts : ts * 1000);
    }
    const s = String(ts).trim();
    if (!s) return null;
    if (/^-?\d+(?:\.\d+)?$/.test(s)) {
      const n = Number(s);
      return Number.isFinite(n) ? Math.round(n > 1e12 ? n : n * 1000) : null;
    }
    const ms = Date.parse(s);
    return Number.isFinite(ms) ? Math.round(ms) : null;
  }
  function fmtClockTs(ts) {
    const ms = toEpochMs(ts);
    if (ms == null) return '—';
    const d = new Date(ms);
    if (isNaN(d.getTime())) return '—';
    return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}:${String(d.getSeconds()).padStart(2, '0')}`;
  }
  function elapsedFromTs(ts, now = Date.now()) {
    const ms = toEpochMs(ts);
    if (ms == null) return null;
    return Math.max(0, (now - ms) / 1000);
  }
  function fmtAgo(iso) {
    if (!iso) return '';
    const secs = Math.max(0, Math.floor((Date.now() - Date.parse(iso)) / 1000));
    if (!isFinite(secs)) return '';
    if (secs < 10) return t('刚刚更新', 'Just now');
    if (secs < 60) return `${secs}s${t('前', ' ago')}`;
    const mins = Math.floor(secs / 60);
    if (mins < 60) return `${mins}m${t('前', ' ago')}`;
    return `${Math.floor(mins / 60)}h${t('前', ' ago')}`;
  }
  function localDateStr(dateObj = new Date()) {
    const d = dateObj instanceof Date ? dateObj : new Date(dateObj);
    if (isNaN(d.getTime())) return '';
    return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
  }
  function clampCacheHit(input, cached) {
    if (!input || input <= 0 || cached == null || cached < 0 || cached > input) return null;
    return Math.min(100, Math.max(0, (cached / input) * 100));
  }
  function setText(el, txt) {
    if (!el) return;
    el._lastHtml = undefined;
    if (el.textContent !== txt) el.textContent = txt;
  }
  function setHtml(el, html) {
    if (!el) return false;
    if (el._lastHtml === html) return false;
    el._lastHtml = html;
    el.innerHTML = html;
    return true;
  }
  function $(id) { return document.getElementById(id); }

  function showToast(status, message) {
    if (!message) return;
    S.toast = { status, message };
    clearTimeout(S.toastTimer);
    renderToast();
    if (status !== 'error') {
      S.toastTimer = setTimeout(() => {
        S.toast = null;
        renderToast();
      }, 3200);
    }
  }

  function renderToast() {
    let host = $('zgs-toast-host');
    if (!host) {
      host = document.createElement('div');
      host.id = 'zgs-toast-host';
      document.body.appendChild(host);
    }
    if (!S.toast) {
      host.innerHTML = '';
      return;
    }
    const cls = S.toast.status === 'error' ? 'toast error' : S.toast.status === 'pending' ? 'toast pending' : 'toast ok';
    host.innerHTML = `<div class="${cls}">
      <span class="toast-msg">${esc(S.toast.message)}</span>
      <button class="toast-x" data-act="dismissToast">✕</button>
    </div>`;
  }

  // ═══════════════════════════════════════════════════════════════════════
  // SHARED UI COMPONENT PRIMITIVES (One system for Usage/Quota/Router/Settings)
  // ═══════════════════════════════════════════════════════════════════════

  function uiBanner(tone, contentHtml, rightHtml = '') {
    const cls = tone ? `banner banner-${tone}` : 'banner';
    return `<div class="${cls}"><div class="min-0">${contentHtml}</div>${rightHtml}</div>`;
  }

  function uiEmpty(text) {
    return `<div class="empty-state">${esc(text)}</div>`;
  }

  function uiSegBar(segments) {
    if (!segments || !segments.length) return '';
    return `<div class="bar-rail">${segments.map(s =>
      `<div class="bar-seg" style="width:${esc(s.pct)}%;background:${esc(s.color)}"${s.title ? ` title="${esc(s.title)}"` : ''}></div>`
    ).join('')}</div>`;
  }

  function uiViewBar(titleHtml, leftHtml = '', rightHtml = '') {
    return `<div class="view-bar">${titleHtml}${leftHtml}<div class="spacer"></div>${rightHtml}</div>`;
  }

  function uiModal({ bgKey, title, headerRight = '', body, footer = '', compact = false }) {
    return `<div class="modal-bg" data-modal-bg="${esc(bgKey)}">
      <div class="modal${compact ? ' modal-sm' : ''}">
        <div class="card-head">
          <b class="text-hero">${esc(title)}</b>
          <div class="row shrink-0">${headerRight}</div>
        </div>
        ${body}
        ${footer ? `<div class="card-head">${footer}</div>` : ''}
      </div>
    </div>`;
  }

  function renderModal() {
    let host = $('zgs-modal-host');
    if (!host) {
      host = document.createElement('div');
      host.id = 'zgs-modal-host';
      document.body.appendChild(host);
    }
    const imp = S.parts.accounts?.importPreview;
    if (imp && imp.open) {
      const rows = imp.accounts || [];
      setHtml(host, uiModal({
        bgKey: 'import',
        title: t('导入 Codex 账号预览', 'Import Codex Accounts Preview'),
        headerRight: `<button class="close-btn" data-act="cancelCodexImport">✕</button>`,
        body: `
          ${imp.error ? uiBanner('danger', esc(imp.error)) : ''}
          <div class="card-sub">${t(`已解析 ${imp.fileCount} 个文件，发现 ${rows.length} 个账号`, `Parsed ${imp.fileCount} file(s), ${rows.length} account(s)`)}${imp.skipped > 0 ? ` · ${t(`跳过 ${imp.skipped} 条无效项`, `${imp.skipped} skipped`)}` : ''}</div>
          <div class="import-list">
            ${rows.length === 0
              ? uiEmpty(t('未在所选文件中发现有效 Codex 登录', 'No valid Codex logins found'))
              : rows.map(a => `<label class="setting-row clickable">
                  <div class="row-sm min-0">
                    <input type="checkbox" class="imp-chk" value="${esc(a.id)}" ${a.imported ? '' : 'checked'}>
                    <b class="trunc">${esc(a.label)}</b>
                    ${a.plan ? `<span class="badge">${esc(a.plan)}</span>` : ''}
                    ${a.imported ? `<span class="badge">${t('已存在', 'Imported')}</span>` : ''}
                  </div>
                  <span class="muted text-xs shrink-0">${esc(a.id)}</span>
                </label>`).join('')}
          </div>`,
        footer: `
          <button class="btn" data-act="cancelCodexImport">${t('取消', 'Cancel')}</button>
          <div class="row shrink-0">
            <button class="btn" data-act="confirmCodexImportAll" ${rows.length === 0 ? 'disabled' : ''}>${t('全部导入', 'Import All')}</button>
            <button class="btn primary" data-act="confirmCodexImportSelected" ${rows.length === 0 ? 'disabled' : ''}>${t('导入所选', 'Import Selected')}</button>
          </div>`,
      }));
      return;
    }

    if (S.subEdit) {
      const se = S.subEdit;
      setHtml(host, uiModal({
        bgKey: 'subedit',
        title: t('设置订阅日期', 'Set Subscription Date'),
        compact: true,
        headerRight: `<button class="close-btn" data-act="cancelSubEdit">✕</button>`,
        body: `
          <div class="row-sm min-0">
            <b class="trunc">${esc(se.label)}</b>
            ${se.badge ? `<span class="badge">${esc(se.badge)}</span>` : ''}
          </div>
          <div class="card-sub">${t('仅在上游接口未提供订阅日期时生效；若上游返回实时日期将自动优先使用上游。', 'Used only when the provider API omits a subscription date; live provider dates always take precedence.')}</div>
          <div class="setting-row">
            <span class="text-body">${t('到期 / 下次续费日', 'Expiry / next renewal')}</span>
            <input type="date" id="sub-edit-date" value="${esc(se.activeUntil || '')}">
          </div>
          <div class="setting-row">
            <span class="text-body">${t('续费顺延方式', 'Renewal rollover')}</span>
            <select id="sub-edit-cycle">
              <option value="none" ${se.renewCycle === 'none' ? 'selected' : ''}>${t('固定到期日（不顺延）', 'Fixed date (no rollover)')}</option>
              <option value="monthly" ${se.renewCycle === 'monthly' ? 'selected' : ''}>${t('每月自动顺延', 'Monthly auto-rollover')}</option>
              <option value="yearly" ${se.renewCycle === 'yearly' ? 'selected' : ''}>${t('每年自动顺延', 'Yearly auto-rollover')}</option>
            </select>
          </div>`,
        footer: `
          <div>${se.hasExisting ? `<button class="btn" data-act="clearSubEdit">${t('清除', 'Clear')}</button>` : ''}</div>
          <div class="row shrink-0">
            <button class="btn" data-act="cancelSubEdit">${t('取消', 'Cancel')}</button>
            <button class="btn primary" data-act="saveSubEdit">${t('保存', 'Save')}</button>
          </div>`,
      }));
      return;
    }

    if (S.routerConfirm) {
      const c = S.routerConfirm;
      setHtml(host, uiModal({
        bgKey: 'rconfirm',
        title: t('确认执行 Router 控制操作', 'Confirm Router Control'),
        compact: true,
        headerRight: `<button class="close-btn" data-act="cancelRouterConfirm">✕</button>`,
        body: `
          <div class="text-body">${esc(c.summary)}</div>
          <div class="card-sub">${t('将向本机 Router 发送控制指令，请确认目标任务无误。', 'This will send a live control request to local Router.')}</div>`,
        footer: `
          <button class="btn" data-act="cancelRouterConfirm">${t('取消', 'Cancel')}</button>
          <button class="btn primary" data-act="confirmRouterControl">${t('确认执行', 'Confirm')}</button>`,
      }));
      return;
    }

    if (S.modalJson != null) {
      const rec = S.modalRecord;
      const summaryRows = rec ? [
        [t('任务', 'Task'), rec.displayName || rec.headline || rec.task || rec.sourceTaskId || rec.requestId || rec.id],
        [t('状态 / 结果', 'State / Outcome'), rec.outcome || rec.status || rec.phase || rec.state],
        [t('槽位 / 项目', 'Slot / Project'), rec.slotId || rec.slotLabel || rec.projectName || rec.repoBranchKey],
        [t('排队 / 占用', 'Queue / Occupied'), `${rec.queueSeconds != null ? fmtSlotDur(rec.queueSeconds) : '—'} / ${rec.occupiedSeconds != null ? fmtSlotDur(rec.occupiedSeconds) : (rec.executionSeconds != null ? fmtSlotDur(rec.executionSeconds) : '—')}`],
        [t('等待 / 阻塞原因', 'Reason / Error'), rec.waitingReason || rec.dirtySummary || rec.lastError || rec.error],
      ].filter(([, v]) => v != null && String(v).trim() !== '' && String(v) !== '— / —') : [];
      setHtml(host, uiModal({
        bgKey: 'json',
        title: t('任务记录详情', 'Record Detail'),
        headerRight: `
          <button class="btn" data-act="copyModal">${S.copyStatus || t('复制 JSON', 'Copy JSON')}</button>
          <button class="close-btn" data-act="closeModal">✕</button>`,
        body: `
          ${summaryRows.length ? `<div class="detail-kv">${summaryRows.map(([k, v]) => `<div><span class="muted">${esc(k)}:</span> <b>${esc(String(v))}</b></div>`).join('')}</div>` : ''}
          <pre>${esc(S.modalJson)}</pre>`,
      }));
      return;
    }
    setHtml(host, '');
  }

  // ═══════════════════════════════════════════════════════════════════════
  // PERSISTENT TOPBAR + VIEW SHELLS (Zero topbar jump when switching tabs!)
  // ═══════════════════════════════════════════════════════════════════════

  function ensurePersistentFrame() {
    const root = $('app');
    if ($('zgs-topbar') && $('zgs-view-body') && root.dataset.locale === S.locale) {
      return;
    }
    root.dataset.locale = S.locale;
    const navs = [
      ['usage', t('吞吐', 'Usage')],
      ['quota', t('额度', 'Quota')],
      ['router', 'Router'],
      ['settings', t('设置', 'Settings')],
    ];
    root.innerHTML = `
      <div class="topbar" id="zgs-topbar">
        <span class="status-dot" id="top-dot"></span>
        <div class="pills nav-tabs" id="top-nav-tabs">
          ${navs.map(([k, lbl]) => `<button class="pill nav-tab" data-nav="${k}">${lbl}</button>`).join('')}
        </div>
        <span class="card-sub top-meta trunc" id="top-meta"></span>
        <div class="spacer"></div>
        <button class="icon-btn ${S.light ? 'active' : ''}" id="btn-theme" data-act="toggleTheme" title="${t('切换浅色/深色', 'Toggle theme')}">${S.light ? '☀' : '☾'}</button>
        <button class="icon-btn ${S.pinned ? 'active' : ''}" id="btn-pin" data-act="togglePin" title="${t('固定/取消固定窗口', 'Pin/unpin window')}">${S.pinned ? t('已固定', 'Pinned') : t('固定', 'Pin')}</button>
        <button class="close-btn" data-act="hide" title="${t('关闭 (Esc)', 'Close (Esc)')}">✕</button>
      </div>
      <div class="view-body" id="zgs-view-body"></div>`;
  }

  function mountShell(view) {
    ensurePersistentFrame();
    S.mountedView = view;
    syncTopbarControls();
    const body = $('zgs-view-body');
    setText($('top-meta'), '');
    if (view === 'quota') {
      body.innerHTML = `
        ${uiViewBar(
          `<span class="title" id="q-title">${t('账号额度总览', 'Account Quotas')}</span>`,
          `<div class="pills" id="q-filters"></div>`,
          `<span class="card-sub shrink-0" id="q-updated"></span>
          <button class="btn" id="btn-refresh-quota" data-act="refreshQuota">${t('刷新', 'Refresh')}</button>
          <button class="btn" id="btn-sync-cockpit" data-act="syncCockpit">${t('导入验证', 'Import & Verify')}</button>`
        )}
        <div class="body-scroll" id="q-scroll">
          <div id="q-focus-bar"></div>
          <div id="q-reset-forecast-banner"></div>
          <div id="q-strategy-banner"></div>
          <div class="cards-grid" id="q-grid"></div>
        </div>`;
      return;
    }

    if (view === 'router') {
      body.innerHTML = `
        ${uiViewBar(
          `<span class="title trunc" id="r-title">Router</span>`,
          `<span class="badge gen" id="r-running">${t('运行', 'Run')} 0</span>
          <span class="badge" id="r-queued">${t('排队', 'Queue')} 0</span>
          <div class="pills" id="r-scope-pills">
            <button class="pill" data-rscope="today">${t('今日', 'Today')}</button>
            <button class="pill" data-rscope="all">${t('全部', 'All')}</button>
          </div>
          <div class="pills" id="r-mode-pills">
            <button class="pill" data-rmode="live">${t('实时', 'Live')}</button>
            <button class="pill" data-rmode="history">${t('历史', 'History')}</button>
          </div>`,
          `<button class="tiny-btn" data-act="exportRouterCsv" title="${t('导出当前项目历史 CSV', 'Export CSV')}">CSV</button>
          <span class="card-sub shrink-0 tnum" id="r-clock"></span>
          <input class="search-input search-inline" id="routerSearch" placeholder="${t('筛选槽位 / 任务...', 'Filter slots / tasks...')}" value="${esc(S.routerSearch)}">`
        )}
        <div class="body-scroll" id="r-scroll">
          <div class="col" id="r-banner"></div>
          <div class="chip-bar" id="r-projects"></div>
          <div class="card" id="r-occ-card"></div>
          <div class="card">
            <div class="card-head">
              <span class="card-title" id="r-slots-title">${t('验证槽位池', 'Verify Slots')}</span>
              <span class="card-sub trunc" id="r-slots-sub"></span>
            </div>
            <div class="cards-grid" id="r-slots-grid"></div>
          </div>
          <div id="r-godot-section"></div>
          <div id="r-active-section"></div>
          <div id="r-queue-card"></div>
          <div id="r-history-card"></div>
        </div>`;
      return;
    }

    if (view === 'settings') {
      body.innerHTML = `
        ${uiViewBar(`<span class="title">${t('设置与模块管理', 'Settings & Modules')}</span>`)}
        <div class="body-scroll" id="s-scroll">
          <div class="card" id="s-dock-card"></div>
          <div class="card" id="s-general-card"></div>
          <div class="card" id="s-forecast-card"></div>
          <div class="card" id="s-mailsync-card"></div>
          <div class="card" id="s-modules-card"></div>
          <div class="card" id="s-codex-card"></div>
          <div class="card" id="s-about-card"></div>
        </div>`;
      return;
    }

    // Default: Usage View
    const allProvs = ['codex', 'agy', 'grok', 'claude'];
    body.innerHTML = `
      ${uiViewBar(
        `<span class="title">${t('实时吞吐与用量', 'Live Throughput & Usage')}</span>`,
        `<div class="pills" id="u-scope-pills">
          <button class="pill" data-scope="">${t('全部', 'All')}</button>
          ${allProvs.map(id => `<button class="pill" data-scope="${id}"><span class="dot" style="background:${PROV_COLORS[id]}"></span>${PROV_NAMES[id]}</button>`).join('')}
        </div>`
      )}
      <div class="body-grid">
        <div class="col col-scroll">
          <div class="card">
            <div class="card-head">
              <span class="card-title trunc" id="u-rate-title">${t('30秒实时总吞吐', '30s Live Throughput')}</span>
              <span class="card-sub shrink-0" id="u-rate-sub">${t('纯模型输出 · 30s 滑动窗口', 'Pure LLM · 30s window')}</span>
            </div>
            <div class="hero-row">
              <div><span class="hero-num" id="u-hero-num">—</span><span class="hero-unit">tok/s</span></div>
              <span class="card-sub">${t('累计', 'Total')} <b class="text-hero tnum" id="u-all-total">—</b></span>
            </div>
            <div class="active-models-bar" id="u-active-models" style="display:none"></div>
            <div class="spark-wrap">
              <svg class="spark-svg" viewBox="0 0 270 40" preserveAspectRatio="none">
                <defs><linearGradient id="sg" x1="0" y1="0" x2="0" y2="1">
                  <stop id="sg-stop0" offset="0%" stop-color="#7aa2f7" stop-opacity="0.34"/>
                  <stop id="sg-stop1" offset="100%" stop-color="#7aa2f7" stop-opacity="0.02"/>
                </linearGradient></defs>
                <path id="u-spark-area" d="M0,40 L270,40 Z" fill="url(#sg)"/>
                <path id="u-spark-line" d="M0,38 L270,38" fill="none" stroke="#7aa2f7" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round"/>
              </svg>
            </div>
            <div class="bar-rail" id="u-rate-rail"></div>
            <div class="legend" id="u-rate-legend"></div>
          </div>

          <div class="split-strip">
            <div class="split-cell"><span><span class="dot" style="background:var(--ok)"></span> ${t('生成中', 'Generating')}</span><span class="val" id="u-gen-cnt">0</span></div>
            <div class="split-cell"><span><span class="dot" style="background:var(--purple)"></span> ${t('工具中', 'Tools')}</span><span class="val" id="u-tool-cnt">0</span></div>
          </div>

          <div class="card">
            <div class="card-head">
              <span class="card-title trunc" id="u-act-title">${t('用量与 API 等效总计', 'Usage & API-Equiv Total')}</span>
              <div class="row-sm shrink-0">
                <div class="pills" id="u-grain-pills" style="display:none">
                  <button class="pill" data-grain="daily" title="${t('按日热力图', 'Daily heatmap')}">${t('按日', 'Day')}</button>
                  <button class="pill" data-grain="weekly" title="${t('按周柱状图', 'Weekly bars')}">${t('按周', 'Wk')}</button>
                </div>
                <div class="pills" id="u-period-pills">
                  <button class="pill" data-period="today" title="${t('本日', 'Today')}">${t('日', '1d')}</button>
                  <button class="pill" data-period="week" title="${t('近7天', 'Last 7 days')}">${t('周', '7d')}</button>
                  <button class="pill" data-period="30d" title="${t('近30天', 'Last 30 days')}">${t('月', '30d')}</button>
                  <button class="pill" data-period="all" title="${t('总量 / 12周', 'All-time / 12w')}">${t('总', 'All')}</button>
                </div>
              </div>
            </div>
            <div id="u-activity-viz"></div>
            <div class="heat-tip" id="u-heat-tip"></div>
            <div id="u-grand-total-box"></div>
            <div id="u-usd-grid"></div>
            <div id="u-agent-totals"></div>
          </div>

          <div class="card">
            <div class="card-head">
              <span class="card-title">${t('本机资源与网络', 'System & Network')}</span>
              <span class="card-sub tnum" id="u-sys-top">CPU — · RAM —</span>
            </div>
            <div class="card-head text-sm tnum">
              <span class="muted trunc" id="u-sys-io">Disk — · GPU —</span>
              <span class="muted shrink-0" id="u-net-meta"></span>
            </div>
            <div class="card-head text-body tnum">
              <span class="text-rx" id="u-net-rx">↓ —</span>
              <span class="text-tx" id="u-net-tx">↑ —</span>
              <span class="muted" id="u-net-tot"></span>
            </div>
            <div id="u-top-procs"></div>
          </div>
        </div>

        <div class="col">
          <div class="card sessions-card">
            <div class="card-head">
              <span class="card-title trunc" id="u-sess-title">${t('活跃与近期会话', 'Active & Recent Chats')}</span>
              <span class="card-sub shrink-0">${t('点击会话展开详情 · 主值=纯模型速', 'Click row for details · Main=LLM')}</span>
            </div>
            <input class="search-input" id="sessSearch" placeholder="${t('按标题 / 模型 / 项目筛选...', 'Filter by title / model / project...')}" value="${esc(S.search)}">
            <div class="sess-list" id="u-sess-list"></div>
          </div>
          <div class="card model-speed-card" id="u-model-card" style="display:none">
            <div class="card-head">
              <span class="card-title trunc">${t('模型与思考档位', 'Model & effort')}</span>
              <span class="card-sub shrink-0">${t('点击筛选 · 加权均速', 'Filter · Weighted speed')}</span>
            </div>
            <div class="mini-table-wrap" id="u-model-table"></div>
          </div>
        </div>
      </div>`;
  }

  // ═══════════════════════════════════════════════════════════════════════
  // SURGICAL DOMAIN PATCHERS (Zero scroll reset, zero dropdown disruption!)
  // ═══════════════════════════════════════════════════════════════════════

  function syncTopbarControls() {
    document.body.className = `${S.light ? 'light' : 'dark'}${S.noAnim ? ' no-anim' : ''}`;
    document.querySelectorAll('#top-nav-tabs .nav-tab').forEach(btn => {
      btn.classList.toggle('active', btn.dataset.nav === S.view);
    });
    const dot = $('top-dot');
    if (dot && S.view !== 'usage' && S.view !== 'router') {
      dot.style.background = DEFAULT_ACCENT;
      dot.style.boxShadow = `0 0 8px ${DEFAULT_ACCENT}`;
    }
    const btnTheme = $('btn-theme');
    if (btnTheme) {
      btnTheme.classList.toggle('active', S.light);
      setText(btnTheme, S.light ? '☀' : '☾');
    }
    const btnPin = $('btn-pin');
    if (btnPin) {
      btnPin.classList.toggle('active', S.pinned);
      setText(btnPin, S.pinned ? t('已固定', 'Pinned') : t('固定', 'Pin'));
    }
  }

  function patchUsageLive() {
    if (S.mountedView !== 'usage') return;
    const live = S.parts.live || {};
    const rate = live.liveRate || {};
    const sys = live.system || {};
    const turns = live.turns || [];
    const modelSpeeds = live.modelSpeeds || [];
    const scope = S.selectedProvider;
    const provs = rate.providers || [];
    const scopedProv = scope ? provs.find(p => p.providerId === scope) : null;
    const heroRate = scope ? (scopedProv ? scopedProv.windowTokS : 0) : (rate.totalTokS ?? 0);
    const heroConfirmed = scope ? (scopedProv?.confirmedTokS ?? 0) : (rate.measuredTokS ?? 0);
    const heroEstimated = scope ? (scopedProv?.estimatedTokS ?? 0) : (rate.estimatedTokS ?? 0);
    const hasRate = scope ? (scopedProv && scopedProv.windowTokS > 0) : (rate.totalTokS != null);
    const genCount = scope ? (scopedProv?.generating ?? 0) : (rate.generatingCount ?? 0);
    const toolCount = scope ? (scopedProv?.tools ?? 0) : (rate.toolsCount ?? 0);
    const accent = scope ? (PROV_COLORS[scope] || DEFAULT_ACCENT) : DEFAULT_ACCENT;
    const providerName = PROV_NAMES[scope] || scope;
    const contributing = (scope ? [scopedProv] : provs).filter(p => p?.windowTokS > 0);

    const dot = $('top-dot');
    if (dot) { dot.style.background = accent; dot.style.boxShadow = `0 0 8px ${accent}`; }
    document.querySelectorAll('#u-scope-pills .pill').forEach(p => {
      p.classList.toggle('active', (p.dataset.scope || '') === scope);
    });
    setText($('u-rate-title'), `${scope ? providerName + ' ' : ''}${t('30秒实时总吞吐', '30s Live Throughput')}`);
    setText(
      $('u-rate-sub'),
      heroEstimated >= 0.05
        ? t(`已确认 ${fmt1dp(heroConfirmed)} + 在途≈${fmt1dp(heroEstimated)}`, `Conf ${fmt1dp(heroConfirmed)} + Live ≈${fmt1dp(heroEstimated)}`)
        : t('纯模型输出 · 30s 滑动窗口', 'Pure LLM · 30s window')
    );

    // Update SVG sparkline paths in-place (scoped strictly to selected provider when filtered!)
    const history = scope ? scopedProv?.sparkline60s : rate.sparkline60s;
    const hasHistory = Array.isArray(history) && history.length > 1;
    const pts = hasHistory ? history : [0, 0];
    const heroDisplayVal = hasHistory ? pts.at(-1) : heroRate;
    setText($('u-hero-num'), hasRate ? fmtHeroRate(heroDisplayVal) : '—');
    setText($('u-gen-cnt'), String(genCount));
    setText($('u-tool-cnt'), String(toolCount));
    const amEl = $('u-active-models');
    if (amEl) {
      const activeModels = scope ? (scopedProv?.activeModels || []) : (rate.activeModels || []);
      if (activeModels.length > 0) {
        if (amEl.style) amEl.style.display = '';
        const pendingProvTag = (m) => {
          const list = scope ? (scopedProv ? [scopedProv] : []) : (rate.providers || []);
          const items = list
            .map(p => ({
              name: p.displayName || PROV_NAMES[p.providerId] || p.providerId,
              cnt: (p.activeModels || []).filter(pm => pm.pending).reduce((s, pm) => s + (pm.count || 0), 0),
            }))
            .filter(x => x.cnt > 0);
          if (!items.length && m.providerId) {
            return PROV_NAMES[m.providerId] || m.providerId;
          }
          if (items.length === 1) return items[0].name;
          return items.sort((a, b) => b.cnt - a.cnt).map(x => `${x.name} ${x.cnt}`).join('/');
        };
        const amHtml = activeModels.map(m => {
          const isPending = !!m.pending;
          const label = isPending ? t('待识别', 'Pending') : m.label;
          const col = isPending ? 'var(--muted)' : (PROV_COLORS[m.providerId] || DEFAULT_ACCENT);
          const provTag = isPending ? pendingProvTag(m) : '';
          const tip = isPending
            ? t(
                `${label}${provTag ? `（${provTag}）` : ''}：进行中 ${m.count}（生成中 ${m.generating} · 工具中 ${m.tools}）`,
                `${label}${provTag ? ` (${provTag})` : ''}: ${m.count} active (${m.generating} generating · ${m.tools} tools)`
              )
            : t(
                `${m.label}：进行中 ${m.count}（生成中 ${m.generating} · 工具中 ${m.tools}）`,
                `${m.label}: ${m.count} active (${m.generating} generating · ${m.tools} tools)`
              );
          const cls = isPending ? 'active-model-pill pending' : 'active-model-pill';
          return `<span class="${cls}" title="${esc(tip)}"><span class="dot" style="background:${col}"></span><span class="am-name">${esc(label)}</span><span class="am-cnt tnum">×${esc(m.count)}</span></span>`;
        }).join('');
        setHtml(amEl, amHtml);
      } else {
        if (amEl.style) amEl.style.display = 'none';
        setHtml(amEl, '');
      }
    }
    const max = Math.max(10, ...pts) * 1.1;
    const w = 270, h = 40;
    const coords = pts.map((v, i) => [(i / (pts.length - 1)) * w, h - 2 - ((Math.max(0, v) / max) * (h - 6))]);
    const lineD = coords.map((p, i) => `${i ? 'L' : 'M'}${p[0].toFixed(1)},${p[1].toFixed(1)}`).join(' ');
    const areaD = `${lineD} L${w},${h} L0,${h} Z`;
    const spArea = $('u-spark-area'), spLine = $('u-spark-line');
    if (spArea) spArea.setAttribute('d', areaD);
    if (spLine) { spLine.setAttribute('d', lineD); spLine.setAttribute('stroke', accent); }
    const s0 = $('sg-stop0'), s1 = $('sg-stop1');
    if (s0) s0.setAttribute('stop-color', accent);
    if (s1) s1.setAttribute('stop-color', accent);

    const rail = $('u-rate-rail');
    if (rail) {
      const railHtml = contributing.map(p =>
        `<div class="bar-seg" style="width:${scope ? '100.0' : p.sharePercent.toFixed(1)}%;background:${PROV_COLORS[p.providerId] || DEFAULT_ACCENT}"></div>`
      ).join('');
      setHtml(rail, railHtml);
    }
    const leg = $('u-rate-legend');
    if (leg) {
      const legHtml = contributing.length
        ? contributing.map(p => {
            const estPfx = (p.estimatedTokS >= 0.05 && (p.confirmedTokS || 0) < 0.05) ? '≈' : '';
            const pctLbl = scope
              ? t(`占全局 ${p.sharePercent.toFixed(0)}%`, `${p.sharePercent.toFixed(0)}% of all`)
              : `${p.sharePercent.toFixed(0)}%`;
            return `<span class="legend-item"><span class="dot" style="background:${PROV_COLORS[p.providerId] || DEFAULT_ACCENT}"></span>${esc(p.displayName)} ${estPfx}${fmt1dp(p.windowTokS)} (${pctLbl})</span>`;
          }).join('')
        : `<span class="card-sub">${scope ? t(`${esc(providerName)} 当前 30s 内无活跃输出`, `No active ${esc(providerName)} output in last 30s`) : t('当前 30s 内无活跃模型输出', 'No active model output in last 30s')}</span>`;
      setHtml(leg, legHtml);
    }

    // System & Network (includes Disk R/W, all-engine GPU, NIC count + since, and Top 5 grouped processes!)
    setText($('u-sys-top'), `CPU ${sys.cpuPercent != null ? sys.cpuPercent.toFixed(0) + '%' : '—'} · RAM ${sys.memoryPercent != null ? sys.memoryPercent.toFixed(0) + '%' : '—'}`);
    const fmtRateShort = (b) => {
      const v = Math.max(0, b || 0);
      if (v >= 1024 * 1024 * 1024) return `${(v / (1024 * 1024 * 1024)).toFixed(1)}G`;
      if (v >= 1024 * 1024) return `${(v / (1024 * 1024)).toFixed(1)}M`;
      if (v >= 1024) return `${(v / 1024).toFixed(0)}K`;
      return `${Math.round(v)}B`;
    };
    const diskIo = sys.diskPercent != null
      ? `Disk ${sys.diskPercent.toFixed(0)}%${(sys.diskReadBps != null || sys.diskWriteBps != null) ? ` (R${fmtRateShort(sys.diskReadBps)}/W${fmtRateShort(sys.diskWriteBps)})` : ''}`
      : 'Disk —';
    const gpuIo = sys.gpuPercent != null
      ? `GPU ${sys.gpuPercent.toFixed(0)}%${sys.gpuTopEngine ? ` ${sys.gpuTopEngine}` : ''}`
      : 'GPU —';
    setText($('u-sys-io'), `${diskIo} · ${gpuIo}`);
    const sinceTxt = sys.netSince ? `${fmtLocalShort(sys.netSince).slice(0, 5)}${t('起', '+')}` : '';
    setText($('u-net-meta'), `${sys.netInterfaces ?? 0} NIC${sinceTxt ? ' · ' + sinceTxt : ''}`);
    setText($('u-net-rx'), `↓ ${fmtBytes(sys.netRxBps)}/s`);
    setText($('u-net-tx'), `↑ ${fmtBytes(sys.netTxBps)}/s`);
    setText($('u-net-tot'), `${t('总计', 'Tot')} ${fmtBytes((sys.netTotalRxBytes || 0) + (sys.netTotalTxBytes || 0))}`);
    const tpEl = $('u-top-procs');
    if (tpEl) {
      const procs = sys.topProcesses || [];
      const tpHtml = procs.length > 0
        ? `<div class="proc-list">${procs.map(p => `<div class="proc-row">
            <span class="trunc">${esc(p.name)}${p.count > 1 ? ` <span class="muted">×${esc(p.count)}</span>` : ''}</span>
            <span class="proc-nums"><span>${p.cpuPercent.toFixed(0)}%</span><span>${fmtBytes(p.memoryBytes)}</span>${p.gpuPercent >= 0.5 ? `<span class="accent">G${p.gpuPercent.toFixed(0)}%</span>` : ''}</span>
          </div>`).join('')}</div>`
        : '';
      setHtml(tpEl, tpHtml);
    }

    // Keyed session list reconciliation (preserves scroll position AND expanded turn row!)
    const modelKey = m => JSON.stringify([m.providerId, m.model, m.effort || '']);
    if (S.modelFilter && !modelSpeeds.some(m => modelKey(m) === S.modelFilter)) S.modelFilter = '';
    const q = S.search.trim().toLowerCase();
    const filtered = turns.filter(turn => {
      if (scope && turn.providerId !== scope) return false;
      if (S.modelFilter && modelKey(turn) !== S.modelFilter) return false;
      if (q) {
        const hay = `${turn.title || ''} ${turn.model || ''} ${turn.projectName || ''} ${turn.instanceLabel || ''}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
    setText($('u-sess-title'), `${t('活跃与近期会话', 'Active & Recent Chats')} (${filtered.length})`);
    reconcileSessionsList($('u-sess-list'), filtered);

    // Weighted Model × Effort speeds (scoped strictly to selected provider; strictly pure-LLM avg!)
    const scopedModelSpeeds = scope
      ? modelSpeeds.filter(m => m.providerId === scope)
      : modelSpeeds;
    const dupModelKeys = !scope
      ? new Set(
          scopedModelSpeeds
            .map(m => `${m.model}|${m.effort || ''}`)
            .filter((k, i, a) => a.indexOf(k) !== i)
        )
      : null;
    const mc = $('u-model-card'), mt = $('u-model-table');
    if (mc && mt) {
      if (scopedModelSpeeds.length === 0) {
        mc.style.display = 'none';
      } else {
        mc.style.display = '';
        const mtHtml = `<table class="data-table">
          <thead><tr><th>${t('模型 / 档位', 'Model / Effort')}</th><th class="num">${t('样本', 'N')}</th><th class="num">${t('纯模型均速', 'LLM Avg')}</th><th class="num">${t('峰值', 'Max')}</th></tr></thead>
          <tbody>${scopedModelSpeeds.map(m => `<tr class="clickable ${S.modelFilter === modelKey(m) ? 'selected-model' : ''}" data-model-key="${esc(modelKey(m))}">
            <td class="trunc" title="${esc(m.model)}">${dupModelKeys && dupModelKeys.has(`${m.model}|${m.effort || ''}`) && m.providerId ? `<span class="badge">${esc(PROV_NAMES[m.providerId] || m.providerId)}</span> ` : ''}${esc(m.model)}${m.effort ? ` <span class="badge">${esc(m.effort)}</span>` : ''}</td>
            <td class="num muted">${esc(m.samples)}</td>
            <td class="num val">${m.avgLlmTokS != null ? fmt1dp(m.avgLlmTokS) : '—'}</td>
            <td class="num accent">${m.maxLlmTokS != null ? fmt1dp(m.maxLlmTokS) : '—'}</td>
          </tr>`).join('')}</tbody></table>`;
        const prevMtScroll = mt.scrollTop;
        if (setHtml(mt, mtHtml)) mt.scrollTop = prevMtScroll;
      }
    }
  }

  function reconcileSessionsList(listEl, filtered) {
    if (!listEl) return;
    if (filtered.length === 0) {
      if (listEl.dataset.empty !== '1') {
        listEl.dataset.empty = '1';
        listEl.innerHTML = uiEmpty(t('暂无匹配会话', 'No matching sessions'));
      }
      return;
    }
    if (listEl.dataset.empty === '1') {
      listEl.dataset.empty = '';
      listEl.innerHTML = '';
    }
    const prevScroll = listEl.scrollTop;
    const existing = new Map();
    for (const child of Array.from(listEl.children)) {
      if (child.dataset.tkey) existing.set(child.dataset.tkey, child);
    }

    const desiredKeys = new Set();
    let cursor = listEl.firstElementChild;
    for (const turn of filtered) {
      const key = `${turn.providerId}:${turn.sessionId}:${turn.turnId || ''}`;
      desiredKeys.add(key);
      const isExp = S.expandedTurnKey === key;
      const html = renderSessionInner(turn, isExp);
      let row = existing.get(key);
      if (!row) {
        row = document.createElement('div');
        row.className = 'sess-row';
        row.dataset.tkey = key;
      }
      if (row._lastHtml !== html) {
        row._lastHtml = html;
        row.innerHTML = html;
      }
      if (row !== cursor) {
        listEl.insertBefore(row, cursor);
      } else {
        cursor = cursor.nextElementSibling;
      }
    }

    // Remove stale rows without replacing the scroll container.
    for (const child of Array.from(listEl.children)) {
      if (child.dataset.tkey && !desiredKeys.has(child.dataset.tkey)) {
        child.remove();
      }
    }
    listEl.scrollTop = prevScroll;
  }

  function renderSessionInner(turn, expanded) {
    const pcol = PROV_COLORS[turn.providerId] || DEFAULT_ACCENT;
    const phaseCls = turn.phase === 'generating' ? 'gen' : turn.phase === 'tools' ? 'tools' : '';
    const phaseTxt = turn.phase === 'generating' ? t('生成中', 'Gen')
      : turn.phase === 'tools' ? t('工具中', 'Tools')
      : turn.phase === 'completed' ? t('完成', 'Done')
      : turn.phase === 'interrupted' ? t('中断', 'Abort')
      : t('空闲', 'Idle');
    const primarySpd = turn.lastResponseTokS != null
      ? `${fmt1dp(turn.lastResponseTokS)} tok/s`
      : (turn.turnAvgTokS != null ? `${fmt1dp(turn.turnAvgTokS)} tok/s` : '—');
    const subSpd = turn.windowTokS >= 0.05
      ? (turn.estimatedTokS >= 0.05 && (turn.confirmedTokS || 0) < 0.05
          ? `${t('在途≈', 'Live ≈')}${fmt1dp(turn.windowTokS)}`
          : (turn.estimatedTokS >= 0.05
              ? `${t('30s', '30s')} ${fmt1dp(turn.windowTokS)} (≈${turn.estimatedTokS.toFixed(0)})`
              : `${t('30s贡献', '30s')} ${fmt1dp(turn.windowTokS)}`))
      : (turn.turnAvgTokS != null && turn.lastResponseTokS != null
          ? `${t('整轮', 'Turn')} ${fmt1dp(turn.turnAvgTokS)}`
          : '');
    const inOut = (turn.inputTokens || turn.outputTokens)
      ? `${fmtTok(turn.inputTokens || 0)}→${fmtTok(turn.outputTokens || 0)}`
      : '';
    const ttft = turn.firstTokenSeconds != null && turn.firstTokenSeconds > 0
      ? ` · TTFT ${turn.firstTokenSeconds.toFixed(1)}s`
      : '';
    const projChip = turn.projectName && turn.projectName !== turn.title
      ? `<span class="chip">${esc(turn.projectName)}</span>`
      : '';
    const cacheStr = turn.cacheHitPercent != null && turn.cacheHitPercent <= 100
      ? ` · ${t('缓存', 'Cache')} ${turn.cacheHitPercent.toFixed(0)}%`
      : '';
    const detailHtml = expanded ? `<div class="sess-detail">
      <span>${t('开始', 'Start')}: <b>${fmtLocalShort(turn.startedAt)}</b></span>
      <span>${t('耗时', 'Elapsed')}: <b>${turn.elapsedSeconds != null ? turn.elapsedSeconds.toFixed(1) + 's' : '—'}</b></span>
      <span>${t('输入/输出', 'In/Out')}: <b>${fmtTok(turn.inputTokens)} / ${fmtTok(turn.outputTokens)}</b></span>
      <span>${t('缓存读取', 'Cache Read')}: <b>${fmtTok(turn.cachedInputTokens)}</b></span>
      <span>${t('纯模型速', 'LLM')}: <b>${turn.lastResponseTokS != null ? fmt1dp(turn.lastResponseTokS) + ' tok/s' : '—'}</b></span>
      <span>${t('整轮均速', 'Turn Avg')}: <b>${turn.turnAvgTokS != null ? fmt1dp(turn.turnAvgTokS) + ' tok/s' : '—'}</b></span>
    </div>` : '';
    return `<div class="sess-top">
      <span class="badge"><span class="dot" style="background:${pcol}"></span> ${esc(turn.instanceLabel)}${turn.instanceRemainingPercent != null ? ' · ' + turn.instanceRemainingPercent.toFixed(0) + '%' : ''}</span>
      <span class="badge ${phaseCls}">${phaseTxt}</span>
      <span class="sess-title" title="${esc(turn.title || turn.projectName || turn.sessionId)}">${esc(turn.title || turn.projectName || turn.sessionId.slice(0, 12))}</span>
      <div class="speed-col">
        <div class="speed-main">${primarySpd}</div>
        ${subSpd ? `<div class="speed-sub">${subSpd}</div>` : ''}
      </div>
    </div>
    <div class="sess-bot muted text-sm">
      <span class="trunc">${esc(turn.model || '—')}${turn.effort ? ' · ' + esc(turn.effort) : ''}${projChip}</span>
      <span class="shrink-0">${inOut}${ttft}${cacheStr}</span>
    </div>${detailHtml}`;
  }

  function patchUsageLedger() {
    if (S.mountedView !== 'usage') return;
    const token = S.parts.ledger || {};
    const scope = S.selectedProvider;
    const accent = scope ? (PROV_COLORS[scope] || DEFAULT_ACCENT) : DEFAULT_ACCENT;
    setText($('u-all-total'), fmtTok(token.allTimeTotal));

    document.querySelectorAll('#u-period-pills .pill').forEach(p => {
      p.classList.toggle('active', p.dataset.period === S.period);
    });
    const grainWrap = $('u-grain-pills');
    if (grainWrap) {
      grainWrap.style.display = (S.period === 'all' || S.period === '30d') ? '' : 'none';
      grainWrap.querySelectorAll('.pill').forEach(p => {
        p.classList.toggle('active', p.dataset.grain === S.grain);
      });
    }

    const titleMap = {
      today: t('今日用量与金额', 'Today Usage & Cost'),
      week: t('近7天用量与金额', '7-Day Usage & Cost'),
      '30d': t('近30天用量与金额', '30-Day Usage & Cost'),
      all: t('总量与12周统计', 'All-Time & 12-Week'),
    };
    const lblMap = {
      today: t('今日', 'Today'),
      week: t('近7天', '7-Day'),
      '30d': t('近30天', '30-Day'),
      all: t('累计总量', 'All-Time'),
    };
    setText($('u-act-title'), titleMap[S.period] || t('用量与 API 等效总计', 'Usage & API-Equiv Total'));

    const rawRows = (token.periods && token.periods[S.period]) || [];
    const customOrder = S.parts.settings?.settings?.usageProviderOrder || [];
    const scopes = $('u-scope-pills');
    if (scopes) {
      for (const b of scopes.querySelectorAll('[data-scope]')) {
        const idx = customOrder.indexOf(b.dataset.scope);
        b.style.order = !b.dataset.scope ? -1 : idx < 0 ? customOrder.length : idx;
        b.draggable = !!b.dataset.scope;
      }
    }
    const collapsed = S.parts.settings?.settings?.usageBoardCollapsedLedgers || [];
    const periodRows = [...rawRows].sort((a, b) => {
      const ia = customOrder.indexOf(a.providerId);
      const ib = customOrder.indexOf(b.providerId);
      if (ia >= 0 && ib >= 0) return ia - ib;
      if (ia >= 0) return -1;
      if (ib >= 0) return 1;
      return (b.tokens || 0) - (a.tokens || 0);
    });

    const grand = (token.periodTotals && token.periodTotals[S.period]) || {
      tokens: periodRows.reduce((s, r) => s + (r.tokens || 0), 0),
      inputTokens: periodRows.reduce((s, r) => s + (r.inputTokens || 0), 0),
      cacheReadTokens: periodRows.reduce((s, r) => s + (r.cacheReadTokens || 0), 0),
      usdEstimate: null,
      costPartial: false,
    };
    const grandHit = grand.cacheHitPercent != null
      ? grand.cacheHitPercent
      : clampCacheHit(grand.inputTokens, grand.cacheReadTokens);
    const periodTag = lblMap[S.period] || '';

    // 1) All-Agent Combined Grand Total Card (always visible even when filtering a single Agent!)
    const grandEl = $('u-grand-total-box');
    if (grandEl) {
      const partialNote = grand.costPartial
        ? t('含少量无公开价模型，用 + 标示下界估算', 'Includes unpriced models (+ lower-bound estimate)')
        : t('基于各平台官方公开 API 单价、长上下文及缓存价表估算', 'Estimated from official published API, long-context & cache rates');
      const grandSegs = periodRows.length > 0 && grand.tokens > 0
        ? periodRows.map(r => ({
            pct: (r.sharePercent || 0).toFixed(1),
            color: PROV_COLORS[r.providerId] || DEFAULT_ACCENT,
            title: `${r.displayName} ${fmtTok(r.tokens)} (${(r.sharePercent || 0).toFixed(0)}%)`,
          }))
        : [];
      const grandHtml = `<div class="grand-box">
        <div class="grand-head">
          <span class="grand-lbl trunc">${t('全 Agent 合并总计', 'All-Agent Combined')} · ${esc(periodTag)}</span>
          <span class="muted text-xs shrink-0">${t('缓存', 'Cache')} <b class="accent">${grandHit != null ? grandHit.toFixed(1) + '%' : '—'}</b></span>
        </div>
        <div class="grand-nums">
          <span class="grand-tok">${fmtTok(grand.tokens)} <span class="muted text-xs">tok</span></span>
          <span class="grand-usd" title="${esc(partialNote)}">${grand.usdEstimate != null ? '≈' : ''}${fmtUsd(grand.usdEstimate, grand.costPartial)}</span>
        </div>
        ${uiSegBar(grandSegs)}
      </div>`;
      setHtml(grandEl, grandHtml);
    }

    // 2) Clean 4-column All-Agent API-Equiv USD Grid (Today / Yesterday / 7d / 30d)
    const usdGridEl = $('u-usd-grid');
    if (usdGridEl) {
      const cells = [
        { k: t('今日', 'Today'), v: token.todayUsdEstimate, p: !!token.todayCostPartial, active: S.period === 'today' },
        { k: t('昨日', 'Yest'), v: token.yesterdayUsdEstimate, p: !!token.yesterdayCostPartial, active: false },
        { k: t('近7天', '7-Day'), v: token.last7dUsdEstimate, p: !!token.last7dCostPartial, active: S.period === 'week' },
        { k: t('近30天', '30-Day'), v: token.last30dUsdEstimate, p: !!token.last30dCostPartial, active: S.period === '30d' },
      ];
      const anyUsd = cells.some(c => (c.v != null && c.v > 0.004) || c.p);
      const gridHtml = anyUsd
        ? `<div class="usd-grid-4">${cells.map(c => `<div class="usd-cell ${c.active ? 'active' : ''}">
            <span class="usd-k">${esc(c.k)}</span>
            <span class="usd-v">${fmtUsd(c.v, c.p)}</span>
          </div>`).join('')}</div>`
        : '';
      setHtml(usdGridEl, gridHtml);
    }

    // 3) Per-Agent Independent Totals List (each Agent's Tokens + Share + own API-Equiv USD + Cache)
    const agentEl = $('u-agent-totals');
    if (agentEl) {
      const rowsHtml = periodRows.length > 0
        ? `<div class="agent-list-head">
            <span class="muted">${t('各 Agent 独立总计', 'Per-Agent Totals')} (${periodRows.length})</span>
            <span class="muted">${scope ? t('点当前项恢复全部', 'Click active to reset') : t('点击筛选会话', 'Click to filter')}</span>
          </div>
          <div class="agent-list">${periodRows.map(r => {
            const isSel = scope === r.providerId;
            const col = PROV_COLORS[r.providerId] || DEFAULT_ACCENT;
            const hitStr = r.cacheHitPercent != null ? `${r.cacheHitPercent.toFixed(0)}%` : '—';
            const nextScope = isSel ? '' : r.providerId;
            const costStr = fmtUsd(r.usdEstimate, !!r.costPartial);
            const tip = r.costPartial
              ? t('包含部分未公开定价模型（+ 下界估算）', 'Contains unpriced models (+ lower-bound)')
              : t('按官方公开 API 价表估算', 'Estimated via official API pricing');
            return `<div class="agent-row ${isSel ? 'active' : ''}" data-scope="${esc(nextScope)}" title="${esc(tip)}">
              <div class="agent-l">
                <span class="dot" style="background:${col}"></span>
                <span class="agent-name">${esc(r.displayName)}</span>
                <span class="agent-share">${(r.sharePercent || 0).toFixed(0)}%</span>
              </div>
              <div class="agent-r">
                <button class="tiny-btn" data-fold-ledger="${esc(r.providerId)}" aria-expanded="${!collapsed.includes(r.providerId)}">${collapsed.includes(r.providerId) ? '+' : '−'}</button>
                  <span class="agent-tok">${fmtTok(r.tokens)}</span>
                <span class="agent-hit" ${collapsed.includes(r.providerId) ? 'hidden' : ''} title="${t('缓存命中率', 'Cache hit')}">${hitStr}</span>
                <span ${collapsed.includes(r.providerId) ? 'hidden' : ''} class="agent-usd ${r.usdEstimate == null ? 'muted' : ''}">${r.usdEstimate != null ? '≈' : ''}${costStr}</span>
              </div>
            </div>`;
          }).join('')}</div>`
        : uiEmpty(t('当前周期暂无用量记录', 'No usage in selected period'));
      setHtml(agentEl, rowsHtml);
    }

    // Unified Activity Visualization synced 1:1 with selected period & daily/weekly grain!
    const hDays = token.heatmap84d || [];
    const dayVal = day => scope ? ((day.byProvider && day.byProvider[scope]) || 0) : (day.total || 0);
    const encodeBreak = (byProv) => {
      if (!byProv) return '';
      return Object.entries(byProv)
        .filter(([, n]) => n > 0)
        .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
        .map(([id, n]) => `${id}:${n}`)
        .join(',');
    };
    const vizEl = $('u-activity-viz');
    let defaultTip = '';
    let vizReplaced = false;
    if (vizEl) {
      let vizHtml = '';
      if (S.period === 'today' || S.period === 'week') {
        const last7 = hDays.slice(-7);
        const vals = last7.map(dayVal);
        const max7 = Math.max(1, ...vals);
        const sum7 = vals.reduce((a, b) => a + b, 0);
        const isTodayOnly = S.period === 'today';
        vizHtml = `<div class="day-bars">${last7.map((day, i) => {
          const v = vals[i];
          const isLast = i === last7.length - 1;
          const pct = v > 0 ? Math.max(6, Math.round((v / max7) * 100)) : 0;
          const op = isTodayOnly ? (isLast ? 1 : 0.28) : 0.90;
          const dLbl = (day.date || '').slice(5);
          const brk = encodeBreak(day.byProvider);
          return `<div class="dbar-item ${isTodayOnly && isLast ? 'dbar-focus' : ''}" data-hdate="${esc(day.date)}" data-hval="${v}" data-htotal="${day.total || 0}" data-hbreak="${esc(brk)}">
            <div class="dbar-track"><div class="dbar-fill" style="height:${pct}%;background:${accent};opacity:${op}"></div></div>
            <span class="dbar-lbl">${esc(dLbl)}</span>
          </div>`;
        }).join('')}</div>`;
        const todayV = vals[vals.length - 1] || 0;
        const avg7 = Math.round(sum7 / Math.max(1, last7.length));
        defaultTip = isTodayOnly
          ? `${t('今日', 'Today')} ${fmtTok(todayV)} · ${t('近7天日均', '7d avg')} ${fmtTok(avg7)}`
          : `${t('近7天日均', '7d avg')} ${fmtTok(avg7)} · ${t('峰值', 'Peak')} ${fmtTok(Math.max(0, ...vals))}`;
      } else if (S.grain === 'weekly') {
        const src = S.period === '30d' ? hDays.slice(-30) : hDays;
        const weeks = [];
        for (let i = -(7 - src.length % 7) % 7; i < src.length; i += 7) {
          const chunk = src.slice(Math.max(i, 0), i + 7);
          if (!chunk.length) continue;
          const wSum = chunk.reduce((acc, d) => acc + dayVal(d), 0);
          const wTot = chunk.reduce((acc, d) => acc + (d.total || 0), 0);
          const byProv = {};
          for (const d of chunk) {
            for (const [pid, n] of Object.entries(d.byProvider || {})) {
              if (n > 0) byProv[pid] = (byProv[pid] || 0) + n;
            }
          }
          const startD = (chunk[0].date || '').slice(5);
          const endD = (chunk[chunk.length - 1].date || '').slice(5);
          weeks.push({ label: endD, range: `${startD} ~ ${endD}`, val: wSum, total: wTot, brk: encodeBreak(byProv) });
        }
        const maxW = Math.max(1, ...weeks.map(w => w.val));
        const totW = weeks.reduce((a, w) => a + w.val, 0);
        vizHtml = `<div class="week-bars" style="grid-template-columns:repeat(${Math.max(1, weeks.length)},1fr)">${weeks.map((wk, idx) => {
          const pct = wk.val > 0 ? Math.max(6, Math.round((wk.val / maxW) * 100)) : 0;
          const isLast = idx === weeks.length - 1;
          return `<div class="wbar-col ${isLast ? 'dbar-focus' : ''}" data-hdate="${esc(wk.range)}" data-hval="${wk.val}" data-htotal="${wk.total}" data-hbreak="${esc(wk.brk)}">
            <div class="dbar-track"><div class="dbar-fill" style="height:${pct}%;background:${accent};opacity:${isLast ? 1 : 0.85}"></div></div>
            <span class="dbar-lbl">${idx % (weeks.length > 6 ? 2 : 1) === 0 || isLast ? esc(wk.label) : ''}</span>
          </div>`;
        }).join('')}</div>`;
        defaultTip = `${t('按周统计', 'Weekly')} · ${t('周均', 'Wk avg')} ${fmtTok(Math.round(totW / Math.max(1, weeks.length)))} · ${t('峰值', 'Peak')} ${fmtTok(maxW)}`;
      } else if (S.period === '30d') {
        const last30 = hDays.slice(-30);
        const vals = last30.map(dayVal);
        const max30 = Math.max(1, ...vals);
        const sum30 = vals.reduce((a, b) => a + b, 0);
        const activeDays = vals.filter(v => v > 0).length;
        vizHtml = `<div class="heatmap-30d">${last30.map((day, idx) => {
          const v = vals[idx];
          const level = v <= 0 ? 0 : Math.min(4, Math.ceil(Math.sqrt(v / max30) * 4));
          const alpha = [0.06, 0.28, 0.52, 0.76, 1.0][level];
          const bg = level === 0 ? 'var(--tray)' : accent;
          const op = level === 0 ? 1 : alpha;
          return `<div class="hcell" style="background:${bg};opacity:${op}" data-hdate="${esc(day.date)}" data-hval="${v}" data-htotal="${day.total || 0}" data-hbreak="${esc(encodeBreak(day.byProvider))}"></div>`;
        }).join('')}</div>`;
        defaultTip = `${t('近30天日均', '30d avg')} ${fmtTok(Math.round(sum30 / Math.max(1, last30.length)))} · ${t('活跃', 'Active')} ${activeDays}/${last30.length}${t('天', 'd')}`;
      } else {
        const vals = hDays.map(dayVal);
        const hMax = Math.max(1, ...vals);
        const hSum = vals.reduce((a, b) => a + b, 0);
        vizHtml = `<div class="heatmap">${hDays.map((day, idx) => {
          const v = vals[idx];
          const level = v <= 0 ? 0 : Math.min(4, Math.ceil(Math.sqrt(v / hMax) * 4));
          const alpha = [0.06, 0.25, 0.48, 0.74, 1.0][level];
          const bg = level === 0 ? 'var(--tray)' : accent;
          const op = level === 0 ? 1 : alpha;
          return `<div class="hcell" style="background:${bg};opacity:${op}" data-hdate="${esc(day.date)}" data-hval="${v}" data-htotal="${day.total || 0}" data-hbreak="${esc(encodeBreak(day.byProvider))}"></div>`;
        }).join('')}</div>`;
        defaultTip = `${t('12周日均', '12w day avg')} ${fmtTok(Math.round(hSum / Math.max(1, hDays.length)))} · ${t('周均', 'Wk avg')} ${fmtTok(Math.round(hSum / 12))}`;
      }
      vizReplaced = setHtml(vizEl, vizHtml);
    }
    S._defaultHeatTip = defaultTip;
    const tip = $('u-heat-tip');
    if (tip) {
      if (vizReplaced && tip.dataset.hovering) {
        delete tip.dataset.hovering;
        clearTimeout(S._heatLeaveTimer);
        S._heatLeaveTimer = 0;
      }
      if (!tip.dataset.hovering) {
        if (tip.classList) tip.classList.remove('active');
        setHtml(tip, esc(defaultTip));
      }
    }
  }

  function patchQuota() {
    if (S.mountedView !== 'quota') return;
    const qData = S.parts.quota || {};
    const cards = qData.quota?.cards || [];
    const meta = qData.cardMeta || {};
    const advice = qData.codexAdvice || [];
    const focusKey = qData.focusCardKey || '';
    const op = S.parts.operation || {};

    setText($('q-title'), `${t('账号额度总览', 'Account Quotas')} (${cards.length})`);
    setText($('q-updated'), fmtAgo(qData.quota?.capturedAt));

    const btnRef = $('btn-refresh-quota');
    if (btnRef) {
      btnRef.disabled = !!op.quotaBusy;
      setText(btnRef, op.quotaBusy ? t('刷新中...', 'Refreshing...') : t('刷新', 'Refresh'));
    }
    const btnSync = $('btn-sync-cockpit');
    if (btnSync) {
      btnSync.disabled = !!op.syncBusy;
      setText(btnSync, op.syncBusy ? t('导入验证中...', 'Importing...') : t('导入验证', 'Import & Verify'));
    }

    const hiddenCount = cards.filter(c => meta[c.key]?.hidden).length;
    const overflowCount = cards.filter(c => meta[c.key]?.dockStatus === 'overflow').length;
    // Auto-fallback if user restored the last hidden item!
    if (S.quotaFilter === 'hidden' && hiddenCount === 0) S.quotaFilter = 'all';
    if (S.quotaFilter === 'overflow' && overflowCount === 0) S.quotaFilter = 'all';

    const filtersEl = $('q-filters');
    if (filtersEl) {
      setHtml(filtersEl, `
        <button class="pill ${S.quotaFilter === 'all' ? 'active' : ''}" data-qfilter="all">${t('全部', 'All')}</button>
        <button class="pill ${S.quotaFilter === 'visible' ? 'active' : ''}" data-qfilter="visible">${t('任务栏显示', 'On Dock')}</button>
        ${overflowCount > 0 ? `<button class="pill ${S.quotaFilter === 'overflow' ? 'active' : ''}" data-qfilter="overflow">${t('溢出', 'Overflow')} (${overflowCount})</button>` : ''}
        ${hiddenCount > 0 ? `<button class="pill ${S.quotaFilter === 'hidden' ? 'active' : ''}" data-qfilter="hidden">${t('已隐藏', 'Hidden')} (${hiddenCount})</button>` : ''}
      `);
    }

    // Focus indicator bar when opened by clicking a specific ring
    const focusEl = $('q-focus-bar');
    if (focusEl) {
      if (focusKey && focusKey !== '__strategy__') {
        const fc = cards.find(c => c.key === focusKey);
        setHtml(focusEl, fc ? uiBanner(
          'accent',
          `${t('已聚焦账号：', 'Focused: ')}<b class="text-hero">${esc(fc.label)}</b>${fc.accountHint ? ` <span class="muted">(${esc(fc.accountHint)})</span>` : ''}`,
          `<button class="tiny-btn" data-act="clearFocusCard">${t('取消聚焦', 'Clear focus')}</button>`
        ) : '');
      } else {
        setHtml(focusEl, '');
      }
    }

    // Official Reset Forecast Banner (Codex & Antigravity)
    const rfEl = $('q-reset-forecast-banner');
    if (rfEl) {
      const rf = qData.resetForecast || null;
      if (!rf || !rf.enabled) {
        setHtml(rfEl, '');
      } else {
        const provOrder = ['codex', 'antigravity'];
        const provEntries = [
          ...provOrder.map(k => rf.providers?.[k]).filter(Boolean),
          ...Object.entries(rf.providers || {})
            .filter(([k]) => !provOrder.includes(k))
            .map(([, v]) => v),
        ];
        const sigMeta = (sig) => {
          switch (sig) {
            case 'imminent': return [t('额度重置预告', 'Scheduled Reset'), 'amber'];
            case 'precursor': return [t('重置预告线索', 'Reset Signal'), 'amber'];
            case 'banked': return [t('可手动重置额度', 'Banked Reset'), 'ok'];
            case 'rolling_out': return [t('正在推送重置', 'Rolling Out'), 'ok'];
            case 'completed': return [t('官方已重置', 'Official Reset'), 'ok'];
            default: return [t('暂无预告', 'Quiet'), ''];
          }
        };
        const hasImminent = provEntries.some(p => p.status === 'imminent' || p.status === 'precursor');
        const hasFreshReset = provEntries.some(p => p.status === 'rolling_out' || p.status === 'completed' || p.status === 'banked');
        const cardCls = hasImminent ? 'card card-forecast-amber' : (hasFreshReset ? 'card card-forecast-ok' : 'card');
        const srcTag = rf.sourceKind === 'custom'
          ? t('自建监控源', 'Custom Feed')
          : rf.fallbackUsed
            ? t('公开源（已回退）', 'Public (Fallback)')
            : rf.sourceKind === 'public'
              ? t('公开结构化源', 'Public Feeds')
              : rf.sourceKind === 'cache'
                ? t('本地缓存', 'Cached')
                : t('等待拉取', 'Pending');
        const rfStamp = rf.generatedAt || rf.capturedAt ? fmtAgo(rf.generatedAt || rf.capturedAt) : '—';
        const recentAll = [];
        for (const p of provEntries) {
          for (const ev of (p.recentEvents || []).slice(0, 4)) {
            recentAll.push({ product: p.product || p.provider, provider: p.provider, ...ev });
          }
        }
        recentAll.sort((a, b) => (Date.parse(b.announcedAt || '') || 0) - (Date.parse(a.announcedAt || '') || 0));
        const tzLabel = localTzLabel();
        const fmtWithTz = (ts) => zh() ? `${tzLabel} ${ts}` : `${ts} ${tzLabel}`;
        const renderProvItem = (p) => {
          const ev = p.activeForecast || p.latestReset || null;
          const [sigLbl, sigCls] = sigMeta(p.status);
          const color = PROV_COLORS[p.provider] || DEFAULT_ACCENT;
          const summary = ev
            ? (zh() ? (ev.summaryZh || ev.translationZh || ev.originalText || sigLbl) : (ev.summaryEn || ev.originalText || ev.summaryZh || sigLbl))
            : t('近期未收到官方全站重置通知', 'No recent official reset notice');
          const postedPart = ev?.announcedAt
            ? ` · ${t('公告于', 'Posted')} <span class="tnum">${esc(fmtWithTz(fmtLocalShort(ev.announcedAt)))}</span>`
            : '';
          const origEtaHint = ev?.etaText && /\b(?:pst|pdt|pt|utc|gmt|est|edt|am|pm)\b/i.test(ev.etaText)
            ? ` <span class="muted">(${t('原帖', 'orig.')} ${esc(ev.etaText)})</span>`
            : '';
          let timeLine = '';
          if (ev?.expectedAt) {
            const expMs = Date.parse(ev.expectedAt);
            const isFuture = isFinite(expMs) && expMs > Date.now();
            const expLabel = fmtWithTz(fmtLocalShort(ev.expectedAt));
            if (ev.expectedTimeExact) {
              const remHtml = isFuture
                ? `<span class="amber tnum">${esc(fmtReset(ev.expectedAt))}${t(' 后', '')}</span>`
                : `<span class="amber">${t('预计已到', 'Due')}</span>`;
              timeLine = `${ev.deadline ? t('最晚', 'By') : t('预计', 'ETA')} <b class="tnum">${esc(expLabel)}</b>${ev.deadline ? t(' 前', '') : ''} · ${remHtml}${origEtaHint}`;
            } else {
              const remHtml = isFuture
                ? `<span class="amber tnum">${t('约 ', 'within ~')}${esc(fmtReset(ev.expectedAt))}${t(' 内', '')}</span>`
                : `<span class="muted">${t('待确认', 'Pending')}</span>`;
              timeLine = `${t('大致预计', 'Approx. by')} <b class="tnum">${esc(expLabel)}${t(' 前', '')}</b> · ${remHtml} · <span class="muted">${t('原帖未定具体钟点', 'Exact hour TBD')}</span>${postedPart}`;
            }
          } else if (p.activeForecast) {
            timeLine = ev?.etaText
              ? `${t('大致预计', 'Approx.')} <b>${esc(ev.etaText)}</b> · <span class="muted">${t('未定具体钟点', 'Exact hour TBD')}</span>${postedPart}`
              : `<span class="muted">${t('具体时间未定', 'Time TBD')}</span>${postedPart}`;
          } else if (ev?.announcedAt) {
            timeLine = `${(!p.activeForecast && p.status === 'quiet') ? t('上次重置', 'Last reset') : t('公告于', 'Posted')} <span class="tnum">${esc(fmtWithTz(fmtLocalShort(ev.announcedAt)))}</span>`;
          }
          const scopeChips = (ev?.modelScope || []).map(m => `<span class="badge">${esc(m)}</span>`).join('');
          const linkBtn = ev?.url
            ? `<button class="tiny-btn" data-notice-url="${esc(ev.url)}">${t('原帖 ↗', 'Source ↗')}</button>`
            : '';
          return `<div class="rf-item">
            <div class="card-head">
              <span class="row-sm min-0"><span class="dot" style="background:${color}"></span><b>${esc(p.product || PROV_NAMES[p.provider] || p.provider)}</b><span class="badge ${sigCls}">${esc(sigLbl)}</span>${scopeChips}</span>
              ${linkBtn}
            </div>
            ${timeLine ? `<div class="card-sub">${timeLine}</div>` : ''}
            <div class="rf-summary">${esc(summary)}</div>
          </div>`;
        };
        const histHtml = S.forecastExpanded && recentAll.length > 0
          ? `<div class="rf-history">${recentAll.slice(0, 8).map(ev => {
              const [sl, sc] = sigMeta(ev.signal);
              const txt = zh() ? (ev.summaryZh || ev.translationZh || ev.originalText || sl) : (ev.summaryEn || ev.originalText || ev.summaryZh || sl);
              const tsText = ev.expectedAt
                ? (ev.expectedTimeExact ? fmtLocalShort(ev.expectedAt) : `${t('约 ', '~')}${fmtLocalShort(ev.expectedAt)}${t('前', '')}`)
                : fmtLocalShort(ev.announcedAt || '');
              return `<div class="rf-hist-row">
                <span class="row-sm min-0"><span class="badge">${esc(ev.product)}</span><span class="badge ${sc}">${esc(sl)}</span><span class="trunc">${esc(txt)}</span></span>
                <span class="row-sm shrink-0 muted tnum">${esc(tsText)}${ev.url ? ` <button class="tiny-btn" data-notice-url="${esc(ev.url)}">↗</button>` : ''}</span>
              </div>`;
            }).join('')}</div>`
          : '';
        setHtml(rfEl, `<div class="${cardCls}">
          <div class="card-head">
            <span class="row-sm min-0">
              <span class="card-title text-hero">${t('官方额度重置预告', 'Official Reset Forecast')}</span>
              <span class="badge ${rf.stale ? 'amber' : 'accent'}">${esc(srcTag)}</span>
              <span class="badge">${esc(tzLabel)}</span>
              ${rf.stale ? `<span class="badge danger">${t('已陈旧', 'Stale')}</span>` : ''}
              <span class="card-sub">${esc(rfStamp)}</span>
            </span>
            <span class="row-sm shrink-0">
              ${recentAll.length > 0 ? `<button class="tiny-btn" data-act="toggleForecastHistory">${S.forecastExpanded ? t('收起历史', 'Hide') : `${t('历史', 'History')} (${recentAll.length})`}</button>` : ''}
              <button class="tiny-btn" data-act="refreshResetForecast" ${op.forecastBusy ? 'disabled' : ''}>${op.forecastBusy ? t('刷新中...', 'Checking...') : t('刷新预告', 'Refresh')}</button>
            </span>
          </div>
          ${rf.error ? `<div class="card-sub danger">${esc(rf.error)}</div>` : ''}
          ${provEntries.length > 0
            ? `<div class="rf-grid">${provEntries.map(renderProvItem).join('')}</div>`
            : `<div class="card-sub">${t('暂未获取到重置预告，点击右侧「刷新预告」或前往设置检查源地址。', 'No forecast data yet. Click Refresh or check Settings.')}</div>`}
          ${histHtml}
        </div>`);
      }
    }

    // Codex Smart Usage Strategy Banner
    const stratEl = $('q-strategy-banner');
    if (stratEl) {
      if (focusKey === '__strategy__') S.strategyExpanded = true;
      const top = advice.find(a => a.state === 'ready') || advice[0];
      if (!top) {
        setHtml(stratEl, '');
      } else {
        const reason = zh() ? top.reasonZh : top.reasonEn;
        const rowsHtml = S.strategyExpanded ? `<div class="strat-list">${advice.map(a => `
          <div class="strat-row">
            <span class="row-sm min-0">${a.priority ? `<span class="badge gen">#${esc(a.priority)}</span>` : `<span class="badge">${esc(a.state)}</span>`}<b class="trunc">${esc(a.label)}</b>${a.badge ? `<span class="badge">${esc(a.badge)}</span>` : ''}</span>
            <span class="muted text-sm shrink-0 tnum">5h ${a.rem5h != null ? a.rem5h.toFixed(0) + '%' : '—'} · 7d ${a.rem7d != null ? a.rem7d.toFixed(0) + '%' : '—'} · ${esc(zh() ? a.reasonZh : a.reasonEn)}</span>
          </div>`).join('')}</div>` : '';
        setHtml(stratEl, `<div class="card card-accent">
          <div class="card-head">
            <span class="row-sm min-0 tnum"><span class="badge gen">${t('Codex 推荐', 'Codex Pick')}</span><b class="text-hero trunc">${esc(top.label)}</b>${top.badge ? `<span class="badge">${esc(top.badge)}</span>` : ''}<span class="shrink-0">· 5h <b>${top.rem5h != null ? top.rem5h.toFixed(0) + '%' : '—'}</b> · 7d <b>${top.rem7d != null ? top.rem7d.toFixed(0) + '%' : '—'}</b></span></span>
            <button class="tiny-btn" data-act="toggleStrategy">${S.strategyExpanded ? t('收起排序', 'Hide') : `${t('查看全部排序', 'All')} (${advice.length})`}</button>
          </div>
          <div class="card-sub">${esc(reason)}</div>
          ${rowsHtml}
        </div>`);
      }
    }

    // Filtered & prioritized account cards
    let shown = cards.filter(c => {
      const st = meta[c.key]?.dockStatus || 'visible';
      if (S.quotaFilter === 'visible') return st === 'visible';
      if (S.quotaFilter === 'overflow') return st === 'overflow';
      if (S.quotaFilter === 'hidden') return !!meta[c.key]?.hidden;
      return true;
    });
    if (focusKey && focusKey !== '__strategy__') {
      shown = [...shown].sort((a, b) => (a.key === focusKey ? -1 : b.key === focusKey ? 1 : 0));
    }

    const agyGroup = (S.parts.settings?.settings?.antigravityPrimaryGroup || 'Gemini Models').toLowerCase();
    const filterCardWindows = (c) => {
      const wins = c.windows || [];
      if (c.provider !== 'antigravity' || !agyGroup || agyGroup === 'all') return wins;
      if (agyGroup === 'auto') {
        const a = wins.filter(w => (w.label || '').toLowerCase().includes('argon'));
        if (a.length) return a;
        const g = wins.filter(w => (w.label || '').toLowerCase().includes('gemini'));
        return g.length ? g : wins;
      }
      if (agyGroup.includes('argon')) {
        const a = wins.filter(w => (w.label || '').toLowerCase().includes('argon'));
        if (a.length) return a;
      }
      if (agyGroup.includes('gemini') || agyGroup.includes('argon')) {
        const g = wins.filter(w => (w.label || '').toLowerCase().includes('gemini'));
        return g.length ? g : wins;
      }
      if (agyGroup.includes('claude') || agyGroup.includes('gpt')) {
        const cg = wins.filter(w => {
          const l = (w.label || '').toLowerCase();
          return l.includes('claude') || l.includes('gpt');
        });
        return cg.length ? cg : wins;
      }
      const custom = wins.filter(w => (w.label || '').toLowerCase().includes(agyGroup));
      return custom.length ? custom : wins;
    };

    const todayLocalDate = qData.todayLocalDate || localDateStr();
    const fmtCalModel = (raw) => {
      const s = String(raw || '').trim();
      if (!s) return '—';
      const atIdx = s.indexOf('@');
      const rawBase = (atIdx >= 0 ? s.slice(0, atIdx) : s).trim();
      const tier = atIdx >= 0 ? s.slice(atIdx + 1).trim().toLowerCase() : '';
      const tail = rawBase.split('/').pop().trim();
      const low = tail.toLowerCase();
      let base = tail;
      const famHit = ['-astra', '-sol', '-luna', '-terra', '-spark']
        .map(f => low.indexOf(f))
        .find(i => i >= 0);
      if (famHit != null && famHit >= 0) {
        const rest = tail.slice(famHit + 1);
        base = rest ? rest[0].toUpperCase() + rest.slice(1) : tail;
      } else if (low.startsWith('gpt-')) {
        base = `GPT-${low.slice(4)}`;
      }
      if (tier === 'priority') return `${base}${t('·快', '·fast')}`;
      if (tier === 'flex') return `${base}·flex`;
      if (tier && tier !== 'standard') return `${base}·${tier}`;
      return base;
    };
    const renderQuotaAverageLines = (te) => {
      if (!te) return '';
      const pb = te.planBaseline && te.planBaseline.cycles > 0 ? te.planBaseline : null;
      const acctAvgUsd = Number.isFinite(te.calibratedAverageUsd) && te.calibratedAverageUsd > 0 ? te.calibratedAverageUsd : null;
      const acctModels = (te.modelEstimates || []).filter(m =>
        (m.calibratedCycles || 0) > 0 && ((m.averageCapacityTokens > 0) || (Number.isFinite(m.averageCapacityUsd) && m.averageCapacityUsd > 0))
      );
      const usePlanScope = !!(pb && ((pb.accounts || 0) > 1 || pb.cycles > (te.calibratedCycles || 0)));
      const rows = [];
      const renderModelChips = (list) => list.slice(0, 3).map(m => {
        const tok = m.averageCapacityTokens > 0 ? `≈${fmtTok(m.averageCapacityTokens)}` : '';
        const usd = !tok && Number.isFinite(m.averageCapacityUsd) && m.averageCapacityUsd > 0 ? `≈${fmtUsd(m.averageCapacityUsd)}` : '';
        const cyc = Number(m.cycles || m.calibratedCycles || 0) || 0;
        return `${esc(fmtCalModel(m.model))} ${tok || usd}${cyc > 0 ? ` (${cyc}${t('轮', 'c')})` : ''}`;
      }).join(' · ');

      if (pb) {
        const planRaw = pb.plan ? String(pb.plan) : '';
        const planName = planRaw ? esc(planRaw[0].toUpperCase() + planRaw.slice(1)) : '';
        const pbCycles = Number(pb.cycles) || 0;
        const pbAccounts = Number(pb.accounts) || 0;
        const scopeTxt = usePlanScope && pbAccounts > 1
          ? t(`${planName ? `${planName} ` : ''}同档均值 (${pbCycles}轮/${pbAccounts}号)`, `${planName ? `${planName} ` : ''}Plan avg (${pbCycles}c/${pbAccounts}a)`)
          : t(`历史均值 (${pbCycles}轮)`, `Calibrated avg (${pbCycles}c)`);
        const usdPart = Number.isFinite(pb.averageCapacityUsd) && pb.averageCapacityUsd > 0
          ? `USD ≈${fmtUsd(pb.averageCapacityUsd)}` : '';
        const medUsdPart = Number.isFinite(pb.medianCapacityUsd) && pb.medianCapacityUsd > 0 && pbCycles > 1
          ? ` (${t('中位', 'med')} ≈${fmtUsd(pb.medianCapacityUsd)})` : '';
        const left = `${scopeTxt}${usdPart ? ` · ${usdPart}${medUsdPart}` : ''}`;
        const pbModels = (pb.models || []).filter(m => m.cycles > 0 && (m.averageCapacityTokens > 0 || m.averageCapacityUsd > 0));
        const right = pbModels.length > 0
          ? `${t('分模型', 'By model')}: ${renderModelChips(pbModels)}`
          : t('分模型待纯单模型样本', 'Per-model awaiting pure span');
        rows.push(`<div class="win-meta muted"><span>${left}</span><span>${right}</span></div>`);
      } else if ((te.calibratedCycles || 0) > 0 && (acctAvgUsd != null || acctModels.length > 0)) {
        const calCycles = Number(te.calibratedCycles) || 0;
        const left = `${t(`历史均值 (${calCycles}轮)`, `Calibrated avg (${calCycles}c)`)}${acctAvgUsd != null ? ` · USD ≈${fmtUsd(acctAvgUsd)}` : ''}`;
        const right = acctModels.length > 0
          ? `${t('分模型', 'By model')}: ${renderModelChips(acctModels)}`
          : t('分模型待纯单模型样本', 'Per-model awaiting pure span');
        rows.push(`<div class="win-meta muted"><span>${left}</span><span>${right}</span></div>`);
      }
      if (usePlanScope && (te.calibratedCycles || 0) >= 2 && (acctAvgUsd != null || acctModels.length > 0)) {
        const calCycles = Number(te.calibratedCycles) || 0;
        const left = `${t(`本号均值 (${calCycles}轮)`, `Acct avg (${calCycles}c)`)}${acctAvgUsd != null ? ` · USD ≈${fmtUsd(acctAvgUsd)}` : ''}`;
        const right = acctModels.length > 0 ? renderModelChips(acctModels) : '';
        rows.push(`<div class="win-meta muted"><span>${left}</span><span>${right}</span></div>`);
      }
      return rows.join('');
    };
    const renderQuotaEstimateLine = (w) => {
      const te = w.tokenEstimate;
      if (!te) return '';
      const hasCurTok = te.currentCapacityTokens != null && te.currentCapacityTokens > 0;
      const hasCurUsd = Number.isFinite(te.currentCapacityUsd) && te.currentCapacityUsd > 0;
      const hasMedTok = te.medianCapacityTokens != null && te.medianCapacityTokens > 0;
      const hasMedUsd = Number.isFinite(te.medianCapacityUsd) && te.medianCapacityUsd > 0;
      const obs = te.observedTokens > 0 ? te.observedTokens : 0;
      const spanNum = Number.isFinite(te.observedSpanPercent) ? te.observedSpanPercent : 0;
      const span = spanNum.toFixed(0);
      const spanLbl = te.source === 'jsonl-closed-bucket' ? t('闭区间', 'Closed') : t('已观测', 'Observed');
      const isMulti = !!te.multiDevicePartial;
      const covPct = te.localCoveragePercent != null ? esc(te.localCoveragePercent) : null;
      const multiText = !isMulti ? ''
        : (covPct != null
          ? t(`含多端·本机约${covPct}%`, `multi-device ~${covPct}% local`)
          : t('含多端·不入历史', 'multi-device, not archived'));
      const multiTag = multiText ? ` · ${multiText}` : '';
      const avgHtml = renderQuotaAverageLines(te);
      if ((hasCurTok || hasCurUsd) && (!isMulti || (!hasMedTok && !hasMedUsd))) {
        const lbl = isMulti ? t('本机估', 'Local est.')
          : (te.preliminary ? t('初估满额', 'Prelim 100%') : t('满额估算', '100% est.'));
        const tokPart = hasCurTok ? `≈${fmtTok(te.currentCapacityTokens)}` : '';
        const usdPart = hasCurUsd ? `${tokPart ? ' · ' : ''}≈${fmtUsd(te.currentCapacityUsd)}` : '';
        const rangePart = (te.capacityTokensMin > 0 && te.capacityTokensMax > 0)
          ? ` (${fmtTok(te.capacityTokensMin)}–${fmtTok(te.capacityTokensMax)})` : '';
        return `<div class="win-meta"><span>${spanLbl} ${span}% · ${fmtTok(obs)} tok${multiTag}</span><span class="${isMulti ? 'amber' : 'ok'}">${lbl} ${tokPart}${usdPart}${rangePart}</span></div>${avgHtml}`;
      }
      const pendingSpan = spanNum >= 5
        ? `${spanLbl} ${span}% (${t('波动待稳', 'volatile')})`
        : `${spanLbl} ${span}%/5%`;
      if (hasMedTok || hasMedUsd) {
        const tokPart = hasMedTok ? `≈${fmtTok(te.medianCapacityTokens)}` : '';
        const usdPart = hasMedUsd ? `${tokPart ? ' · ' : ''}≈${fmtUsd(te.medianCapacityUsd)}` : '';
        const cycles = Number(te.calibratedCycles) || 0;
        const leftMeta = isMulti
          ? `${t('本期', 'Cycle')} ${fmtTok(obs)} tok${multiTag}`
          : `${t('本期', 'Cycle')} ${fmtTok(obs)} tok · ${pendingSpan}`;
        return `<div class="win-meta"><span>${leftMeta}</span><span class="ok">${t('历史中位', 'Hist median')} ${tokPart}${usdPart} (${cycles}${t('轮', 'c')})</span></div>${avgHtml}`;
      }
      return `<div class="win-meta"><span>${t('本期观测', 'Observed')} ${fmtTok(obs)} tok${multiTag}</span><span class="muted">${pendingSpan}${spanNum >= 5 ? '' : t('，待校准', ', pending')}</span></div>${avgHtml}`;
    };
    const windowGroupKey = (label) => {
      const trimmed = String(label || '').trim();
      const dotIdx = trimmed.indexOf('·');
      if (dotIdx > 0 && trimmed.slice(dotIdx + 1).trim()) {
        return trimmed.slice(0, dotIdx).trim().toLowerCase();
      }
      const low = trimmed.toLowerCase();
      if (!low || ['5h', '7d', '1w', '1d', '24h', '30d'].includes(low)) return null;
      return low;
    };
    const sameWeeklyGroup = (shortLabel, weeklyLabel) => {
      const sg = windowGroupKey(shortLabel);
      const wg = windowGroupKey(weeklyLabel);
      if (sg == null) return wg == null;
      return wg == null || sg === wg;
    };
    const scrollEl = $('q-scroll');
    const prevScroll = scrollEl ? scrollEl.scrollTop : 0;
    const grid = $('q-grid');
    if (grid) {
      const gridHtml = shown.length === 0
        ? uiEmpty(t('暂无符合条件的账号额度', 'No matching quota accounts'))
        : shown.map(c => {
            const cm = meta[c.key] || {};
            const isHidden = !!cm.hidden;
            const dockStatus = cm.dockStatus || 'visible';
            const dockId = cm.dockId || '';
            const isFocused = focusKey && c.key === focusKey;
            const statusLbl = dockStatus === 'visible' ? t('任务栏 ✓', 'Dock ✓')
              : dockStatus === 'overflow' ? t('溢出 +N', 'Overflow')
              : dockStatus === 'tier_filtered' ? t('档位已筛', 'Tier filtered')
              : dockStatus === 'disabled' ? t('模块关闭', 'Disabled')
              : t('已隐藏 · 恢复', 'Hidden');
            const shownWins = filterCardWindows(c);
            const shownLabels = new Set(shownWins.map(w => w.label));
            const allWindows = [...shownWins, ...(c.windows || []).filter(w => !shownLabels.has(w.label))];
            const otherLow = c.provider === 'antigravity'
              ? (c.windows || []).find(w => !shownLabels.has(w.label) && !w.unlimited && w.usedPercent != null && (100 - w.usedPercent) <= 20)
              : null;
            const metaBadges = quotaBenefitBadges(c, todayLocalDate);
            return `<div class="card ${isHidden ? 'card-dim' : ''} ${isFocused ? 'card-focus' : ''}">
              <div class="card-head">
                <div class="row-sm min-0">
                  <span class="dot" style="background:${esc(c.accent)}"></span>
                  <b class="text-hero trunc">${esc(c.label)}</b>
                  ${cm.inUse ? `<span class="badge ok">${t('在用', 'Active')}</span>` : ''}
                  ${c.badge ? `<span class="badge">${esc(c.badge)}</span>` : ''}
                </div>
                <span class="row-sm shrink-0">
                  ${(!cm.providerHasSubscription || cm.manualSubscription) ? `<button class="tiny-btn ${cm.manualSubscription ? '' : 'muted'}" data-edit-sub="${esc(c.key)}">${cm.manualSubscription ? t('改订阅日', 'Edit sub') : t('+ 订阅日', '+ Sub')}</button>` : ''}
                  ${dockId ? `<button class="tiny-btn ${isHidden ? 'muted' : ''}" data-toggle-hide="${esc(dockId)}" data-card-key="${esc(c.key)}" data-provider="${esc(c.provider)}" data-next-hidden="${isHidden ? '0' : '1'}">${statusLbl}</button>` : ''}
                </span>
              </div>
              <div class="card-head">
                <span class="card-sub trunc">${esc(c.accountHint || c.source)}</span>
                ${c.capturedAt ? `<span class="card-sub shrink-0">${fmtAgo(c.capturedAt)}</span>` : ''}
              </div>
              ${metaBadges.length ? `<div class="chip-bar">${metaBadges.join('')}</div>` : ''}
              ${otherLow ? `<div class="amber text-xs">⚠ ${t('其他分组低余量', 'Other group low')}: ${esc(otherLow.label)} ${fmtQuotaPct(100 - otherLow.usedPercent)}</div>` : ''}
              ${c.balanceText ? `<div class="hero-num hero-md">${esc(c.balanceText)}</div>` : ''}
              ${c.error ? `<div class="danger text-body">⚠ ${esc(c.error)}</div>` : ''}
              ${allWindows.map(w => {
                const rem = w.unlimited ? 100 : (w.usedPercent != null ? Math.max(0, Math.min(100, 100 - w.usedPercent)) : null);
                const healthyCol = PROV_COLORS[c.provider] || c.accent || DEFAULT_ACCENT;
                const resetMs = w.resetsAt ? Date.parse(w.resetsAt) : NaN;
                const resetPassed = Number.isFinite(resetMs) && resetMs <= Date.now();
                const blockingWeekly = allWindows
                  .filter(sw => sw.label !== w.label && !sw.unlimited
                    && (sw.durationSeconds >= 432000 || /7d|1w/i.test(sw.label || ''))
                    && sameWeeklyGroup(w.label, sw.label)
                    && sw.usedPercent >= 99.5
                    && (!sw.resetsAt || Date.parse(sw.resetsAt) > Date.now()));
                const weeklyReset = blockingWeekly.map(sw => sw.resetsAt).filter(Boolean).sort().at(-1);
                const isWeeklyBlocked = w.pace?.status === 'weekly_blocked' && blockingWeekly.length > 0;
                const rawPace = w.pace;
                const paceObj = rawPace
                  ? (rawPace.status === 'weekly_blocked'
                    ? (isWeeklyBlocked ? rawPace : null)
                    : (resetPassed ? null : rawPace))
                  : null;
                const col = isWeeklyBlocked ? '#ec6b7e' : (rem == null ? '#64748b' : rem <= 15 ? '#ec6b7e' : rem <= 30 ? '#e6b566' : healthyCol);
                const paceTxt = paceObj
                  ? (zh() ? paceObj.labelZh : paceObj.labelEn)
                  : (resetPassed && w.usedPercent >= 1
                    ? t('重置时间已到 · 待刷新', 'Reset reached · Refreshing')
                    : (!resetPassed && !rawPace ? (w.paceHint || '') : ''));
                const paceCls = paceObj ? ((paceObj.status === 'exhausted' || paceObj.status === 'weekly_blocked') ? 'danger' : paceObj.status === 'warning' ? 'amber' : 'muted') : 'muted';
                return `<div class="q-win">
                  <div class="card-head text-body tnum">
                    <span class="trunc">${esc(w.label)}</span>
                    <span class="shrink-0"><b>${w.unlimited ? '∞' : (rem != null ? fmtQuotaPct(rem) : '—')}</b> <span class="muted">· ${isWeeklyBlocked && weeklyReset ? t('解除周限 ', 'Unblocks ') + fmtReset(weeklyReset) : fmtReset(w.resetsAt)}</span></span>
                  </div>
                  <div class="prog-track"><div class="prog-fill" style="width:${rem ?? 0}%;background:${esc(col)}"></div></div>
                  ${renderQuotaEstimateLine(w)}
                  ${(paceTxt || w.previousReset) ? `<div class="win-meta">
                    <span class="${paceCls} trunc">${esc(paceTxt)}</span>
                    ${w.previousReset ? `<span class="muted shrink-0">${t('上轮余', 'Prev')} ${fmtQuotaPct(w.previousReset.remainingPercent)} (${esc(fmtLocalShort(w.previousReset.capturedAt))})</span>` : ''}
                  </div>` : ''}
                </div>`;
              }).join('')}
            </div>`;
          }).join('');
      setHtml(grid, gridHtml);
    }
    if (scrollEl) scrollEl.scrollTop = prevScroll;
  }

  /// In-place 1s text-only Router clock ticker — ZERO innerHTML rebuilds, ZERO hover flash, ZERO scroll reset!
  function tickRouterClocks() {
    if (S.mountedView !== 'router') return;
    setText($('r-clock'), fmtClockTs(Date.now()));
    const router = S.parts.router?.router;
    const now = router?.stale ? toEpochMs(router.observedAt) : Date.now();
    document.querySelectorAll('[data-rts]').forEach(el => {
      const secs = now == null ? null : elapsedFromTs(el.dataset.rts, now);
      const kind = el.dataset.rkind;
      if (secs == null) return;
      if (kind === 'slotrun') {
        setText(el, `${t('占槽', 'Occupied')} ${fmtDur(secs)}`);
      } else if (kind === 'hb') {
        setText(el, ` · ${t('心跳', 'hb')} ${fmtDur(secs)}${t('前', ' ago')}`);
      } else if (kind === 'wait') {
        setText(el, fmtDur(secs));
        el.classList.toggle('amber', secs >= 600);
      } else {
        setText(el, fmtDur(secs));
      }
    });
  }

  function patchRouter() {
    if (S.mountedView !== 'router') return;
    const rd = S.parts.router || {};
    const r = rd.router || {};
    const v = r.verifyOverview || {};
    const slots = v.slots || [];
    const vActive = v.active || [];
    const vQueue = v.queued || [];
    const dQueue = r.directQueued || [];
    const projs = r.projects || [];
    const activeViews = r.activeViews || [];
    const todayDate = rd.todayDate || localDateStr(new Date());
    const histMeta = rd.historyMeta || {};
    const vCounts = v.counts || {};
    const adm = v.admission || null;
    const compAdm = r.computeAdmission || v.computeAdmission || null;
    const branchLocks = v.branchLocks || [];
    const blockedCount = v.blockedSummary?.count ?? r.verifyBlockedCount
      ?? vActive.filter(a => a && a.phase === 'blocked_needs_operator').length;

    const isGenericSlotLabel = lbl => {
      const s = String(lbl || '').trim().toLowerCase();
      return !s || ['pob 无头', 'pob headless', '无头', 'headless', '验证槽位', 'verify slot'].includes(s);
    };
    const fmtHostLabel = (hostId, slotId) => {
      const h = String(hostId || '').trim();
      if (h) {
        const low = h.toLowerCase();
        if (low === 'local' || low === 'localhost') return '9950';
        if (low === 'zgs-dev-macos-01' || low.includes('macos') || low.includes('m5')) return 'M5';
        const base = h.split('.')[0].replace(/^zgs-(?:dev-)?/i, '') || h.split('.')[0];
        return base.slice(0, 14);
      }
      const sid = String(slotId || '').trim().toLowerCase();
      if (
        sid.includes('_m5_')
        || sid.includes('-m5-')
        || sid.endsWith('_m5')
        || sid.endsWith('-m5')
        || sid.startsWith('m5_')
        || sid.startsWith('m5-')
      ) return 'M5';
      if (
        sid.startsWith('pob_gui')
        || sid.startsWith('pob_headless')
        || sid.startsWith('p5_headless')
        || sid.startsWith('p5_gui')
        || sid.startsWith('p5_')
        || sid.startsWith('ze_host')
        || sid.startsWith('local_')
      ) return '9950';
      return '';
    };
    const repoPrefix = raw => {
      const s = String(raw || '').trim();
      if (!s) return '';
      const idx = s.indexOf(':');
      if (idx === 0) return '';
      return (idx > 0 ? s.slice(0, idx) : s).trim();
    };
    const mergedProjs = (() => {
      const out = [...projs];
      const seen = new Set();
      for (const p of out) {
        if (p?.key) seen.add(String(p.key).trim().toLowerCase());
        if (p?.name) seen.add(String(p.name).trim().toLowerCase());
      }
      for (const s of slots) {
        const repo = repoPrefix(s?.repoBranchKey);
        const low = repo.toLowerCase();
        if (!repo || seen.has(low)) continue;
        seen.add(low);
        out.push({ key: repo, name: repo, v6Derived: true });
      }
      return out;
    })();
    const fmtSlotRev = s => {
      if (s?.revisionLabel) return String(s.revisionLabel);
      if (s?.loadedChangeset != null && Number(s.loadedChangeset) > 0) return `cs${s.loadedChangeset}`;
      const raw = String(s?.loadedRev || '').trim();
      if (!raw) return '';
      if (/^cs:/i.test(raw)) return `cs${raw.slice(3).trim()}`;
      if (/^[0-9a-f]{10,}$/i.test(raw)) return raw.slice(0, 7);
      return raw.slice(0, 12);
    };
    const slotHostMap = new Map();
    const labelDupCounts = new Map();
    for (const s of slots) {
      const dl = String(s?.displayLabel || '').trim();
      if (dl) labelDupCounts.set(dl, (labelDupCounts.get(dl) || 0) + 1);
      if (s?.slotId) {
        const hl = s.hostLabel || fmtHostLabel(s.hostId, s.slotId);
        if (hl) slotHostMap.set(s.slotId, hl);
      }
    }
    const cleanSlotName = s => {
      if (s?.slotDisplayName) return String(s.slotDisplayName);
      const sid = String(s?.slotId || '').trim();
      const dl = String(s?.displayLabel || '').trim();
      if (!dl) return sid;
      if (sid && (isGenericSlotLabel(dl) || (labelDupCounts.get(dl) || 0) > 1)) return sid;
      return dl;
    };
    const slotCanCheckin = s => {
      if (typeof s?.canCheckin === 'boolean') return s.canCheckin;
      if (Array.isArray(s?.capabilities)) return s.capabilities.includes('checkin');
      return null;
    };
    const cleanTaskText = (it) => {
      if (it?.displayName) return String(it.displayName);
      const raw = String(it?.task || it?.sourceTaskId || it?.id || '');
      const idx = raw.indexOf(' · ');
      if (idx > 0 && isGenericSlotLabel(raw.slice(0, idx))) return raw.slice(idx + 3).trim();
      return raw;
    };

    const scrollEl = $('r-scroll');
    const prevScroll = scrollEl ? scrollEl.scrollTop : 0;

    const dot = $('top-dot');
    if (dot) {
      const col = (!r.available || r.attention) ? '#ec6b7e'
        : r.state === 'running' ? '#4cc3a8'
        : r.state === 'cleanup' ? '#e6b566' : '#7aa2f7';
      dot.style.background = col;
      dot.style.boxShadow = `0 0 8px ${col}`;
    }
    const stateZh = r.stale ? t('数据过期 · 只读', 'Stale · Read-only') : !r.available ? t('未连接', 'Offline')
      : r.state === 'running' ? t('运行中', 'Running')
      : r.state === 'cleanup' ? t('清理中', 'Reclaiming')
      : r.state === 'queued' ? t('排队中', 'Queued')
      : r.state === 'idle' ? t('空闲', 'Idle') : (r.state || t('未知','Unknown'));
    setText($('r-title'), `Router · ${stateZh}`);
    setText($('r-running'), `${t('运行', 'Run')} ${r.runningCount ?? 0}`);
    setText($('r-queued'), `${t('排队', 'Queue')} ${r.queuedCount ?? 0}`);
    document.querySelectorAll('#r-scope-pills .pill').forEach(p => {
      p.classList.toggle('active', p.dataset.rscope === S.routerScope);
    });
    document.querySelectorAll('#r-mode-pills .pill').forEach(p => {
      p.classList.toggle('active', (p.dataset.rmode === 'history') === S.routerHistoryMode);
    });

    // Offline / Stale & Verify Admission Banner (uses unified banner + chip-bar primitives)
    const bannerEl = $('r-banner');
    if (bannerEl) {
      const parts = [];
      if (histMeta.incomplete) parts.push(uiBanner('danger', t('历史记录未完整加载，请刷新', 'History incomplete. Refresh to retry.')));
      if (rd.detailsMode) {
        parts.push(uiBanner('info', esc(t('任务详情', 'Task details') + ' · ' + (r.instanceId || '—') + ' · ' + fmtClockTs(r.observedAt))));
      }
      if (r.stale) {
        parts.push(uiBanner('danger', `⚠ ${t('Router 服务暂时断连，以下为最后有效只读状态（控制已禁用）', 'Router offline — showing last-good read-only state')}`));
      }
      if (compAdm || adm || (vCounts.blockedSlots > 0) || (vCounts.gateWaiting > 0) || (branchLocks.length > 0) || blockedCount > 0) {
        const chips = [];
        if (compAdm) {
          const engParts = [compAdm.engine || 'v6'];
          if (compAdm.targetSeq != null) engParts.push(`#${compAdm.targetSeq}`);
          if (compAdm.revision) engParts.push(String(compAdm.revision).slice(0, 7));
          if (compAdm.source === 'direct-core-fallback') engParts.push(t('回退18761', 'fallback 18761'));
          chips.push(`<span class="badge">${esc(engParts.join(' · '))}</span>`);
          for (const node of (compAdm.nodes || [])) {
            const reason = zh() ? (node.reasonZh || node.reasonCode || '') : (node.reasonEn || node.reasonCode || '');
            const cls = node.reasonCode === 'dispatchable' ? 'gen'
              : ['offline', 'draining', 'rollout_paused', 'plan_stale'].includes(node.reasonCode) ? 'danger' : 'amber';
            chips.push(`<span class="badge ${cls}">${esc(`${node.hostLabel} ${node.limit}/${node.capacity} ${reason}`.trim())}</span>`);
          }
        }
        if (adm) {
          if (adm.limit != null && !compAdm) chips.push(`<span class="badge">${t('并发上限', 'Limit')} ${esc(adm.limit)}${adm.testLimit != null ? ` / Test ${esc(adm.testLimit)}` : ''}</span>`);
          if (adm.pressure && adm.pressure !== 'normal') chips.push(`<span class="badge amber">${t('负载', 'Pressure')} ${esc(adm.pressure)}</span>`);
          if (adm.cpuPercent != null) chips.push(`<span class="badge">CPU ${Number(adm.cpuPercent).toFixed(0)}%</span>`);
          if (adm.availableMb != null) chips.push(`<span class="badge">${t('可用内存', 'Avail RAM')} ${(Number(adm.availableMb) / 1024).toFixed(1)}G</span>`);
        }
        if (vCounts.blockedSlots > 0) chips.push(`<span class="badge danger">${t('阻塞槽位', 'Blocked Slots')} ${esc(vCounts.blockedSlots)}</span>`);
        if (blockedCount > 0) chips.push(`<span class="badge amber" title="${esc(t('历史 blocked_needs_operator 记录，与当前运行任务分离', 'Historical blocked_needs_operator records separated from live runs'))}">${t('历史阻塞', 'Hist Blocked')} ${esc(blockedCount)}</span>`);
        if (vCounts.gateWaiting > 0) chips.push(`<span class="badge amber">${t('门禁等待', 'Gate Wait')} ${esc(vCounts.gateWaiting)}</span>`);
        if (vCounts.cleanupWaiting > 0) chips.push(`<span class="badge amber">${t('待清理', 'Clean Wait')} ${esc(vCounts.cleanupWaiting)}</span>`);
        if (branchLocks.length > 0) chips.push(`<span class="badge">${t('分支锁', 'Branch Locks')} ${branchLocks.length}</span>`);
        if (chips.length) {
          parts.push(`<div class="chip-bar">${chips.join('')}</div>`);
        }
      }
      setHtml(bannerEl, parts.join(''));
    }

    const projBar = $('r-projects');
    if (projBar) {
      const pHtml = mergedProjs.length > 0
        ? `<button class="pill ${S.routerProject === 'all' ? 'active' : ''}" data-rproj="all">${t('全部项目', 'All Projects')}</button>` +
          mergedProjs.map(p => `<button class="pill ${S.routerProject === p.key ? 'active' : ''}" data-rproj="${esc(p.key)}">${esc(p.name || p.key.slice(0, 8))}</button>`).join('')
        : '';
      setHtml(projBar, pHtml);
    }

    // Slot Occupied Time Summary Card (今日 / 全部, project/slot scoped)
    const occCard = $('r-occ-card');
    if (occCard) {
      const isFiltered = S.routerProject !== 'all' || !!S.routerSlot;
      const daysSrc = isFiltered && Array.isArray(rd.scopedDays) ? rd.scopedDays : (r.historyDays || []);
      const sum = summarizeRouterDays(daysSrc, S.routerScope, todayDate);
      const allSum = S.routerScope === 'today' ? summarizeRouterDays(daysSrc, 'all', todayDate) : null;
      const scopeTag = S.routerSlot
        ? `${t('槽位', 'Slot')} ${S.routerSlot}`
        : (S.routerProject !== 'all'
            ? (mergedProjs.find(p => p.key === S.routerProject)?.name || (S.routerProject.length > 24 ? S.routerProject.slice(0, 8) : S.routerProject))
            : t('全部项目', 'All Projects'));
      const rangeLbl = S.routerScope === 'today' ? `${t('今日', 'Today')} (${todayDate})` : `${t('全部历史', 'All-Time')} (${sum.activeDays}${t('天', 'd')})`;
      const denom = Math.max(1, sum.editor + sum.cleanup + sum.other + sum.unmeasured, sum.occupied);
      const pctStr = v => v > 0 ? ((v / denom) * 100).toFixed(1) + '%' : '0%';
      const segs = [
        { k: t('执行', 'Exec'), v: sum.editor, col: '#4cc3a8', show: sum.editor > 0.05 || sum.measured > 0 },
        { k: t('清理', 'Clean'), v: sum.cleanup, col: '#e6b566', show: sum.cleanup > 0.05 },
        { k: t('准备与等待', 'Overhead'), v: sum.other, col: '#7aa2f7', show: sum.other > 0.05 || sum.measured > 0 },
        { k: t('未拆分', 'Unmeasured'), v: sum.unmeasured, col: '#64748b', show: sum.unmeasured > 0.05 },
      ].filter(x => x.show);

      const recentChips = (daysSrc || []).map(d => {
        const isTod = d.date === todayDate;
        const lbl = d.date.slice(5);
        const dur = d.occupiedSeconds > 0 ? fmtSlotDur(d.occupiedSeconds) : `${d.total}${t('条', '')}`;
        const tip = `${d.date} · ${d.total}${t('条', ' runs')} · ${t('总占用', 'Occupied')} ${fmtSlotDur(d.occupiedSeconds)} (${t('执行', 'Exec')} ${fmtSlotDur(d.editorActiveSeconds)} / ${t('准备', 'Prep')} ${fmtSlotDur(d.routerOverheadSeconds)})`;
        return `<span class="occ-day-chip ${isTod ? 'today' : ''}" title="${esc(tip)}"><span>${esc(lbl)}</span><b>${esc(dur)}</b><span class="muted">${d.total}${t('条', '')}</span></span>`;
      }).join('');

      let occHtml;
      if (rd.historyLoading && isFiltered && daysSrc.length === 0) {
        occHtml = `<div class="card-head">
          <span class="card-title">${t('槽位占用时间', 'Slot Occupancy')} · ${esc(rangeLbl)}</span>
          <span class="card-sub">${t('读取统计中...', 'Loading...')}</span>
        </div>`;
      } else if (sum.occupied > 0) {
        occHtml = `<div class="card-head">
          <span class="card-title trunc">${t('槽位占用时间', 'Slot Occupancy')} · ${esc(rangeLbl)} <span class="badge">${esc(scopeTag)}</span></span>
          <span class="card-sub shrink-0">${sum.total} ${t('条', 'runs')} · <span class="text-ok">${t('成功', 'OK')} ${sum.completed}</span> · <span class="${sum.failed > 0 ? 'danger' : 'muted'}">${t('失败', 'Fail')} ${sum.failed}</span>${sum.cancelled > 0 ? ` · ${t('取消', 'Cancel')} ${sum.cancelled}` : ''}</span>
        </div>
        <div class="occ-kpi-row">
          <span class="occ-kpi"><span class="muted">${t('总占用', 'Total')}</span><span class="occ-kpi-hero">${fmtSlotDur(sum.occupied)}</span></span>
          ${sum.avg != null ? `<span class="occ-kpi"><span class="muted">${t('均占', 'Avg')}</span><span class="val">${fmtSlotDur(sum.avg)}</span></span>` : ''}
          ${histMeta.overlapSavedSeconds > 1 ? `<span class="occ-kpi"><span class="muted">${t('并行省', 'Saved')}</span><span class="val text-ok">${fmtSlotDur(histMeta.overlapSavedSeconds)}</span></span>` : ''}
          ${histMeta.avgReadyToDispatchSeconds != null ? `<span class="occ-kpi"><span class="muted">${t('就绪→派发', 'Ready→Disp')}</span><span class="val">${fmtSlotDur(histMeta.avgReadyToDispatchSeconds)}</span></span>` : ''}
          ${sum.zeroCli > 0 ? `<button class="tiny-btn" data-rcat="script_no_cli" title="${t('筛选未见 CLI 脚本任务', 'Filter zero-CLI script runs')}">${t('未见 CLI', 'No CLI')} ${sum.zeroCli}</button>` : ''}
          ${segs.map(s => `<span class="occ-kpi"><span class="dot" style="background:${s.col}"></span><span class="muted">${s.k}</span><span class="val">${fmtSlotDur(s.v)}</span><span class="muted">${pctStr(s.v)}</span></span>`).join('')}
        </div>
        ${uiSegBar(segs.map(s => ({ pct: ((s.v / denom) * 100).toFixed(2), color: s.col, title: `${s.k} ${fmtSlotDur(s.v)} (${pctStr(s.v)})` })))}
        ${recentChips ? `<div class="occ-days-strip">${recentChips}</div>` : ''}`;
      } else {
        const allHint = allSum && allSum.occupied > 0
          ? `${t('累计总占用', 'All-time occupied')} <b>${fmtSlotDur(allSum.occupied)}</b> (${allSum.total} ${t('条', 'runs')})`
          : t('暂无已结束任务占用统计', 'No finished slot occupancy data yet');
        occHtml = `<div class="card-head">
          <span class="card-title">${t('槽位占用时间', 'Slot Occupancy')} · ${esc(rangeLbl)} <span class="badge">${esc(scopeTag)}</span></span>
          <span class="card-sub">${sum.total} ${t('条', 'runs')}</span>
        </div>
        <div class="card-sub">${allHint}</div>
        ${recentChips ? `<div class="occ-days-strip">${recentChips}</div>` : ''}`;
      }
      setHtml(occCard, occHtml);
    }

    const q = S.routerSearch.trim().toLowerCase();
    const matchProjectValue = (val, target) => {
      if (!val || !target) return false;
      const v = String(val).trim().toLowerCase();
      const tg = String(target).trim().toLowerCase();
      if (!v || !tg) return false;
      return v === tg || v.startsWith(`${tg}:`);
    };
    const activeProjObj = S.routerProject !== 'all'
      ? mergedProjs.find(p => p.key === S.routerProject)
      : null;
    const projTargets = S.routerProject !== 'all'
      ? Array.from(new Set(
          [S.routerProject, activeProjObj?.key, activeProjObj?.name]
            .map(x => String(x || '').trim().toLowerCase())
            .filter(Boolean)
        ))
      : [];
    const matchProject = (item) => {
      if (S.routerProject === 'all') return true;
      if (activeProjObj?.verifySlotId && item.slotId
        && String(item.slotId).trim().toLowerCase() === String(activeProjObj.verifySlotId).trim().toLowerCase()) {
        return true;
      }
      const values = [item.projectKey, item.project, item.projectName, item.repoBranchKey, item.target];
      return values.some(v => v && projTargets.some(tg => matchProjectValue(v, tg)));
    };
    const matchSearch = (item) => {
      if (!q) return true;
      const hl = item.hostLabel || fmtHostLabel(item.hostId, item.slotId);
      const hay = `${item.displayName || ''} ${item.task || ''} ${item.sourceTaskId || ''} ${item.slotDisplayName || ''} ${item.displayLabel || ''} ${item.slotLabel || ''} ${item.slotId || ''} ${hl} ${item.hostId || ''} ${item.repoBranchKey || ''} ${item.phase || ''} ${item.verifyKind || ''}`.toLowerCase();
      return hay.includes(q);
    };
    const matchFilter = (item) => {
      if (!matchProject(item)) return false;
      if (S.routerSlot && (item.slotId || item.slotLabel) !== S.routerSlot) return false;
      return matchSearch(item);
    };

    // The native client binds these indices to this exact overview snapshot.
    // An unresolved older attempt can share a slot name with today's lease.
    const leaseJob = s => {
      const i = s.currentLease?.activeIndex;
      return Number.isInteger(i) ? vActive[i] : null;
    };

    const filteredSlots = slots.filter(s => {
      const act = leaseJob(s);
      const ctx = act ? {
        ...act,
        ...s,
        repoBranchKey: s.repoBranchKey || act.repoBranchKey,
        hostId: s.hostId || act.hostId,
        hostLabel: s.hostLabel || act.hostLabel,
      } : s;
      return matchProject(ctx) && matchSearch(ctx);
    });
    const slotCountTxt = (S.routerProject !== 'all' || q)
      ? `${filteredSlots.length}/${slots.length}`
      : `${slots.length}`;
    setText($('r-slots-title'), `${t('验证槽位池', 'Verify Slots')} (${slotCountTxt})`);
    setText($('r-slots-sub'), S.routerSlot
      ? `${t('已按槽位筛选', 'Filtered')}: ${S.routerSlot} (${t('再点取消', 'click to clear')})`
      : `${mergedProjs.length} ${t('个项目 · 点击槽位筛选', 'projects · click slot')}`);
    const slotsGrid = $('r-slots-grid');
    if (slotsGrid) {
      const slotItems = filteredSlots.map(s => {
        const sid = s.slotId || s.displayLabel || '';
        const selected = S.routerSlot && S.routerSlot === sid;
        const st = s.state || 'idle';
        const busy = !!s.currentLease;
        const reclaiming = ['cleanup', 'reclaiming', 'recovering'].includes(st);
        const alert = ['dirty_blocked', 'offline'].includes(st);
        const act = leaseJob(s);
        const startedTs = s.currentLease?.occupiedSince;
        const taskLbl = act?.displayName || act?.sourceTaskId || (alert ? s.dirtySummary?.error || s.lastError : '') || '';
        const ramStr = s.editorRamMb ? ` · ${(s.editorRamMb / 1024).toFixed(1)}G` : '';
        const mode = s.editorModeActive || s.editorMode || '';
        const rev = fmtSlotRev(s) || '—';
        const hostLbl = s.hostLabel || fmtHostLabel(s.hostId, s.slotId);
        const canCheckin = slotCanCheckin(s);
        return { sid, lbl: cleanSlotName(s), hostLbl, canCheckin, selected, st, busy, reclaiming, alert, act, startedTs, hbTs: busy ? s.heartbeatAt : null, taskLbl, ramStr, mode, rev };
      });
      const slotsHtml = slotItems.length === 0
        ? `<div class="muted">${slots.length > 0 ? t('当前筛选范围内无匹配槽位', 'No matching slots in filter') : t('无验证槽位或服务离线', 'No slots or daemon offline')}</div>`
        : slotItems.map(x => {
            const startedMs = x.busy ? toEpochMs(x.startedTs) : null;
            const hbMs = toEpochMs(x.hbTs);
            const badgeAttr = startedMs != null ? ` data-rts="${startedMs}" data-rkind="slotrun"` : '';
            const hbSpan = hbMs != null ? `<span data-rts="${hbMs}" data-rkind="hb"></span>` : '';
            const badgeCls = x.alert ? 'danger' : x.reclaiming ? 'amber' : x.busy ? 'gen' : '';
            const stText = x.st === 'dirty_blocked' ? t('阻塞', 'blocked')
              : x.st === 'offline' ? t('离线', 'offline')
              : x.st === 'recovering' ? t('恢复中', 'Recovery')
              : x.reclaiming ? t('清理中', 'Cleanup')
              : x.busy ? t('占用中', 'Busy')
              : ['clean', 'idle'].includes(x.st) ? t('空闲', 'Idle') : t('未知', 'Unknown');
            const hostChip = x.hostLbl ? `<span class="badge">${esc(x.hostLbl)}</span>` : '';
            const capChip = x.canCheckin === true
              ? `<span class="badge gen">${t('签入', 'Checkin')}</span>`
              : (x.canCheckin === false ? `<span class="badge">${t('仅验', 'Verify')}</span>` : '');
            return `<div class="card slot-card ${x.selected ? 'slot-active' : ''} ${x.alert ? 'slot-alert' : ''}" data-rslot="${esc(x.sid)}">
              <div class="card-head">
                <span class="row-sm trunc">${hostChip}<b class="trunc">${esc(x.lbl)}</b>${capChip}</span>
                <span class="badge ${badgeCls}"${badgeAttr}>${esc(stText)}</span>
              </div>
              ${x.taskLbl ? `<div class="trunc text-body ${x.alert ? 'danger' : ''}">${esc(x.taskLbl)}${x.act?.phase ? ` <span class="muted">· ${esc(x.act.phase)}</span>` : ''}</div>` : ''}
              <div class="card-sub trunc">${esc(x.mode)} · ${esc(x.rev)}${esc(x.ramStr)}${hbSpan}</div>
            </div>`;
          }).join('');
      setHtml(slotsGrid, slotsHtml);
    }

    const allActive = [];
    for (const s of slots) {
      const lease = s.currentLease;
      if (!lease) continue;
      const a = leaseJob(s) || s;
      const filterItem = a === s ? s : {
        ...s,
        ...a,
        repoBranchKey: a.repoBranchKey || s.repoBranchKey,
        hostId: a.hostId || s.hostId,
        hostLabel: a.hostLabel || s.hostLabel,
      };
      if (!matchFilter(filterItem)) continue;
      const hostLbl = s.hostLabel || fmtHostLabel(s.hostId, s.slotId);
      const canCheckin = slotCanCheckin(s);
      allActive.push({
        raw: { ...a, queueSeconds: lease.queueSeconds, occupiedSeconds: lease.occupiedSeconds },
        direct: false,
        projectKey: a.projectKey || '',
        requestId: lease.submissionId,
        slot: cleanSlotName(s),
        hostLbl,
        canCheckin,
        task: a.displayName || a.sourceTaskId || lease.submissionId,
        phase: a.phase || a.verifyKind || s.state,
        startedAt: lease.occupiedSince,
        queueSeconds: lease.queueSeconds,
      });
    }
    for (const av of activeViews) {
      const cur = (av.current && typeof av.current === 'object')
        ? av.current
        : ((av.requestId && String(av.requestId).trim()) ? av : null);
      if (cur && matchFilter({ ...av, ...cur })) {
        allActive.push({
          raw: cur,
          direct: true,
          recovery: av.resourceRecovery?.primary,
          projectKey: av.projectKey || av.project || '',
          requestId: cur.requestId || '',
          slot: av.projectName || av.project || 'Editor',
          task: cur.displayName || cur.headline || cur.task || cur.requestId || '',
          phase: cur.phase || cur.state || 'running',
          startedAt: cur.startedAt || cur.leasedAt,
          queueSeconds: cur.queueSeconds,
        });
      }
    }

    const mergedQueue = [
      ...vQueue.map(it => ({ ...it, _direct: false })),
      ...dQueue.map(it => ({ ...it, _direct: true })),
    ];
    const filteredQueue = mergedQueue.filter(matchFilter);
    const histItems = rd.historyItems || []; // Server already applied the page filters.
    S._lastRouterRecords = S.routerHistoryMode
      ? histItems
      : [...allActive.map(x => x.raw), ...filteredQueue];

    const canControl = r.available && !r.stale && S.pinned;
    const actionButton = (action, label, pk, id, name, attrs = '', disabled = false) =>
      `<button class="tiny-btn ${action.includes('cancel') || action === 'stop' ? 'danger' : ''}" ${canControl && !disabled ? '' : 'disabled'} data-rctrl="${action}" data-rctrl-proj="${esc(pk)}" data-rctrl-req="${esc(id)}" data-rctrl-lbl="${esc(name)}" ${attrs}>${esc(label)}</button>`;
    const activeButtons = item => {
      if (!item.direct || !item.requestId) return '';
      const button = (action, label) => actionButton(action, label, item.projectKey, item.requestId, item.task);
      return [item.recovery?.action && item.recovery?.nativeStop ? button('stop', t('停止并收尾', 'Stop')) : '',
        button('cancel', t('取消', 'Cancel')), button('release', t('复检清理', 'Recheck'))].join(' ');
    };
    const queueButtons = item => {
      const id = item.requestId || item.id;
      if (!item._direct || !id) return '';
      const ver = item.version || item.queueVersion;
      const rank = Number(item.rank);
      const button = (action, label, pos, disabled) => actionButton(action, label, item.projectKey, id, item.displayName || item.task || id,
        `data-rctrl-qv="${esc(ver || '')}" data-pos="${pos || ''}"`, disabled || !ver || S.routerProject !== item.projectKey);
      return [button('move', t('置顶', 'Top'), 1, rank === 1), button('move', '↑', rank - 1, !(rank > 1)),
        button('move', '↓', rank + 1, !(rank > 0)), button('cancel_queued', t('取消', 'Cancel'))].join(' ');
    };
    const godotEl = $('r-godot-section');
    const godotHasWork = Boolean(
      r.godotAdmission && ((Number(r.godotAdmission.activeCount) || 0) > 0 || (Number(r.godotAdmission.queuedCount) || 0) > 0)
    );
    const godotQueuedCount = godotHasWork ? (Number(r.godotAdmission.queuedCount) || 0) : 0;
    if (godotEl) {
      const g = r.godotAdmission;
      const showGodot = !S.routerHistoryMode && Boolean(g);
      if (!showGodot) {
        setHtml(godotEl, '');
      } else {
        const gActive = Array.isArray(g.active) ? g.active : [];
        const gQueued = Array.isArray(g.queued) ? g.queued : [];
        const laneText = it => it.exclusive ? t('GPU 独占', 'GPU Excl') : (it.gpu ? 'GPU' : 'CPU');
        const laneCls = it => it.exclusive ? 'amber' : (it.gpu ? 'gen' : '');
        const labelHtml = (it, bold) => {
          const proj = it.project ? String(it.project) : '';
          const mode = it.mode ? String(it.mode) : '';
          if (proj && mode && proj.toLowerCase() !== mode.toLowerCase()) {
            return bold
              ? `<b>${esc(proj)}</b> <span class="muted">· ${esc(mode)}</span>`
              : `${esc(proj)} <span class="muted">· ${esc(mode)}</span>`;
          }
          const primary = proj || mode || 'godot';
          return bold ? `<b>${esc(primary)}</b>` : esc(primary);
        };
        const fairBadge = it => {
          if (!it.gpu) return '<span class="badge">CPU</span>';
          const lv = Number(it.fairLevel || 0);
          if (lv >= 2) return '<span class="badge gen">fair v2</span>';
          if (lv === 1) return '<span class="badge">fair v1</span>';
          return `<span class="badge danger">${t('旧版副本', 'legacy')}</span>`;
        };
        const gRows = [
          ...gActive.map(it => {
            const tsMs = toEpochMs(it.sinceUnix);
            const hostChip = `<span class="badge">${esc(it.host || '9950')}</span> `;
            return `<tr>
              <td>${hostChip}<span class="badge gen">${t('运行', 'Run')}</span> <span class="badge ${laneCls(it)}">${esc(laneText(it))}</span></td>
              <td class="trunc">${labelHtml(it, true)}</td>
              <td class="muted tnum">PID ${esc(it.pid)}</td>
              <td><span class="badge">${t('活跃', 'active')}</span></td>
              <td class="num accent val"${tsMs != null ? ` data-rts="${tsMs}" data-rkind="run"` : ''}>—</td>
            </tr>`;
          }),
          ...gQueued.map(it => {
            const tsMs = toEpochMs(it.sinceUnix);
            const seq = it.seq != null ? `#${it.seq}` : '#?';
            return `<tr>
              <td><span class="badge amber">${t('排队', 'Wait')} ${esc(seq)}</span> <span class="badge ${laneCls(it)}">${esc(laneText(it))}</span></td>
              <td class="trunc">${labelHtml(it, false)}</td>
              <td class="muted tnum">PID ${esc(it.pid)}</td>
              <td>${fairBadge(it)}</td>
              <td class="num val"${tsMs != null ? ` data-rts="${tsMs}" data-rkind="wait"` : ''}>—</td>
            </tr>`;
          }),
        ].join('');
        const actCnt = Number(g.activeCount) || 0;
        const qCnt = Number(g.queuedCount) || 0;
        const gpuCnt = Number(g.activeGpuCount) || 0;
        const exCnt = Number(g.activeExclusiveCount) || 0;
        const cpuCnt = Number(g.activeCpuCount) || 0;
        const legacyCnt = Number(g.legacyWaiterCount) || 0;
        const subChips = [
          `GPU ${gpuCnt}${exCnt ? ` (${t('独占', 'excl')} ${exCnt})` : ''}`,
          `CPU ${cpuCnt}`,
          `${t('排队', 'Wait')} ${qCnt}`,
        ];
        const statusChip = legacyCnt > 0
          ? ` <span class="badge danger">${t('旧副本', 'Legacy')} ${esc(legacyCnt)}</span>`
          : (!godotHasWork ? ` <span class="badge">${t('空闲', 'Idle')}</span>` : '');
        const bodyHtml = godotHasWork
          ? `<table class="data-table"><thead><tr><th>${t('通道', 'Lane')}</th><th>${t('项目 / 模式', 'Project / Mode')}</th><th>PID</th><th>${t('协议', 'Proto')}</th><th class="num">${t('时长', 'Time')}</th></tr></thead>
          <tbody>${gRows}</tbody></table>`
          : uiEmpty(t('当前空闲 · 无运行或排队任务', 'Idle · No active or queued Godot jobs'));
        setHtml(godotEl, `<div class="card">
          <div class="card-head">
            <span class="card-title">${t('Godot 调度器', 'Godot Scheduler')} (${esc(actCnt)} / ${esc(qCnt)})${statusChip}</span>
            <span class="card-sub">${esc(subChips.join(' · '))}</span>
          </div>
          ${bodyHtml}
        </div>`);
      }
    }

    const actEl = $('r-active-section');
    if (actEl) {
      const actHtml = (!S.routerHistoryMode && allActive.length > 0) ? `<div class="card">
        <div class="card-head">
          <span class="card-title">${t('正在执行', 'Currently Running')} (${allActive.length})</span>
          <span class="card-sub">${canControl ? t('已固定 · 可执行停止/取消', 'Pinned · Controls unlocked') : t('点击行查看详情 · 固定后可控制', 'Click for detail · Pin to control')}</span>
        </div>
        <table class="data-table"><thead><tr><th>${t('槽位/项目', 'Slot')}</th><th>${t('任务', 'Task')}</th><th>${t('阶段', 'Phase')}</th><th>${t('开始', 'Start')}</th><th class="num">${t('排队', 'Waited')}</th><th class="num">${t('占用', 'Elapsed')}</th><th></th></tr></thead>
        <tbody>${allActive.map((item, idx) => {
          const startedMs = toEpochMs(item.startedAt);
          return `<tr class="clickable" data-rjson="${idx}">
            <td>${item.hostLbl ? `<span class="badge">${esc(item.hostLbl)}</span> ` : ''}<b>${esc(item.slot)}</b>${item.canCheckin === true ? ` <span class="badge gen">${t('签入', 'Checkin')}</span>` : (item.canCheckin === false ? ` <span class="badge">${t('仅验', 'Verify')}</span>` : '')}</td>
            <td class="trunc">${esc(item.task)}</td>
            <td class="muted">${esc(item.phase)}</td>
            <td class="muted tnum">${fmtClockTs(item.startedAt)}</td>
            <td class="num val">${fmtDur(item.queueSeconds)}</td>
            <td class="num accent val"${startedMs != null ? ` data-rts="${startedMs}" data-rkind="run"` : ''}>—</td>
            <td class="actions">${activeButtons(item)}</td>
          </tr>`;
        }).join('')}</tbody></table>
      </div>` : '';
      setHtml(actEl, actHtml);
    }

    const qCard = $('r-queue-card');
    if (qCard) {
      const baseIdx = allActive.length;
      const shownQ = filteredQueue;
      const qHtml = S.routerHistoryMode ? '' : (filteredQueue.length ? `<div class="card">
        <div class="card-head">
          <span class="card-title">${t('等待队列', 'Waiting Queue')} (${filteredQueue.length})</span>
          <span class="card-sub">${t('点击行查看详情', 'Click row for detail')}</span>
        </div>
        <table class="data-table"><thead><tr><th>${t('优先级', 'Prio')}</th><th>${t('分支/目标', 'Target')}</th><th>${t('任务 / 等待原因', 'Task / Wait Reason')}</th><th>${t('入队', 'Queued')}</th><th class="num">${t('已等待', 'Wait')}</th><th></th></tr></thead>
        <tbody>${shownQ.map((item, idx) => {
          const ts = 'queueSince' in item ? item.queueSince : (item.queuedAt || item.createdAt || item.submittedAt);
          const tsMs = toEpochMs(ts);
          const reason = item.waitingReason ? ` <span class="amber text-xs">· ${esc(item.waitingReason)}</span>` : '';
          return `<tr class="clickable" data-rjson="${baseIdx + idx}">
            <td><span class="badge">${esc(item.priority ?? (item._direct ? 'Dir' : ''))}</span></td>
            <td class="muted">${esc(item.repoBranchKey || item.projectName || item.target || item.project || '')}</td>
            <td class="trunc">${esc(item.displayName || item.task || item.sourceTaskId || '')}${reason}</td>
            <td class="muted tnum">${fmtClockTs(ts)}</td>
            <td class="num val"${tsMs != null ? ` data-rts="${tsMs}" data-rkind="wait"` : ''}>—</td>
            <td class="actions">${queueButtons(item)}</td>
          </tr>`;
        }).join('')}</tbody></table>
      </div>` : (godotQueuedCount > 0 ? '' : `<div class="card">${uiEmpty(t('当前无等待排队任务', 'No tasks in waiting queue'))}</div>`));
      setHtml(qCard, qHtml);
    }

    const hCard = $('r-history-card');
    if (hCard) {
      const shownH = histItems;
      const totalH = rd.historyTotal ?? histItems.length;
      const off = rd.historyOffset ?? S.routerOffset ?? 0;
      const hasPrev = off > 0;
      const hasNext = off + shownH.length < totalH;
      const hHtml = !S.routerHistoryMode ? '' : `<div class="card">
        <div class="card-head">
          <span class="card-title">${t('历史记录', 'History')} (${totalH})</span>
          <div class="row-sm shrink-0">
            <select class="input-sm" data-rfilter="category">
              <option value="all" ${S.routerCategory === 'all' ? 'selected' : ''}>${t('全部类型', 'All Types')}</option>
              <option value="compile" ${S.routerCategory === 'compile' ? 'selected' : ''}>Compile</option>
              <option value="editmode" ${S.routerCategory === 'editmode' ? 'selected' : ''}>EditMode</option>
              <option value="playmode" ${S.routerCategory === 'playmode' ? 'selected' : ''}>PlayMode</option>
              <option value="script" ${S.routerCategory === 'script' ? 'selected' : ''}>Script</option>
              <option value="script_no_cli" ${S.routerCategory === 'script_no_cli' ? 'selected' : ''}>${t('未见 CLI', 'No CLI')}</option>
            </select>
            <select class="input-sm" data-rfilter="outcome">
              <option value="all" ${S.routerOutcome === 'all' ? 'selected' : ''}>${t('全部结果', 'All Outcomes')}</option>
              <option value="completed" ${S.routerOutcome === 'completed' ? 'selected' : ''}>${t('成功', 'Completed')}</option>
              <option value="failed" ${S.routerOutcome === 'failed' ? 'selected' : ''}>${t('失败', 'Failed')}</option>
              <option value="cancelled" ${S.routerOutcome === 'cancelled' ? 'selected' : ''}>${t('取消', 'Cancelled')}</option>
            </select>
            <button class="tiny-btn" data-rpage="prev" ${hasPrev ? '' : 'disabled'}>‹</button>
            <span class="muted text-xs tnum">${off + 1}-${Math.min(totalH, off + shownH.length)}</span>
            <button class="tiny-btn" data-rpage="next" ${hasNext ? '' : 'disabled'}>›</button>
          </div>
        </div>
        ${shownH.length === 0
          ? uiEmpty(rd.historyLoading ? t('正在读取历史记录...', 'Loading history...') : t('当前范围内暂无历史记录', 'No history records in scope'))
          : `<table class="data-table"><thead><tr><th>${t('结果', 'Outcome')}</th><th>${t('槽位', 'Slot')}</th><th>${t('任务', 'Task')}</th><th class="num">${t('排队', 'Queue')}</th><th class="num">${t('占用', 'Occupied')}</th><th class="num">${t('时间', 'Time')}</th></tr></thead>
            <tbody>${shownH.map((it, idx) => {
              const out = it.outcome || it.status || '';
              const outCls = (out === 'completed' || out === 'success') ? 'gen' : (out === 'failed' ? 'danger' : '');
              const occ = it.occupiedSeconds != null ? Number(it.occupiedSeconds)
                : (it.executionSeconds != null ? Number(it.executionSeconds) : null);
              const qSec = it.queueSeconds != null ? Number(it.queueSeconds) : null;
              const ts = it.createdLocal || it.createdAt || it.finishedAt;
              const slotName = (it.slotId && String(it.slotId).trim())
                ? String(it.slotId).trim()
                : (!isGenericSlotLabel(it.slotLabel) ? String(it.slotLabel || '') : String(it.projectName || ''));
              const hostLbl = it.hostLabel || (it.slotId && slotHostMap.get(it.slotId)) || fmtHostLabel(it.hostId, it.slotId);
              const isCheckin = typeof it.isCheckin === 'boolean'
                ? it.isCheckin
                : (it.landedChangeset != null ? true : (typeof it.verifyOnly === 'boolean' ? !it.verifyOnly : null));
              const modeBadge = isCheckin === true
                ? `<span class="badge gen">${it.landedChangeset != null ? esc(`${t('签入', 'Land')} cs${it.landedChangeset}`) : t('签入', 'Checkin')}</span>`
                : (isCheckin === false ? `<span class="badge">${t('仅验', 'Verify')}</span>` : '');
              return `<tr class="clickable" data-rjson="${idx}">
                <td><span class="badge ${outCls}">${esc(out)}</span></td>
                <td class="muted">${hostLbl ? `<span class="badge">${esc(hostLbl)}</span> ` : ''}${esc(slotName)} ${modeBadge}</td>
                <td class="trunc">${esc(cleanTaskText(it))}</td>
                <td class="num muted">${qSec != null ? fmtSlotDur(qSec) : '—'}</td>
                <td class="num accent val">${occ != null ? fmtSlotDur(occ) : '—'}</td>
                <td class="num muted">${fmtClockTs(ts)}</td>
              </tr>`;
            }).join('')}</tbody></table>`}
      </div>`;
      setHtml(hCard, hHtml);
    }
    tickRouterClocks();
    if (scrollEl) scrollEl.scrollTop = prevScroll;
    if (S.routerHistoryMode && !rd.historyLoading && S.pendingPage) {
      if (S.pendingPage > 0) hCard?.scrollIntoView({block:'start'});
      else if (scrollEl) scrollEl.scrollTop = scrollEl.scrollHeight;
      S.pendingPage = 0;
    }
  }

  function patchSettings() {
    if (S.mountedView !== 'settings') return false;
    // Never clobber an active <select> or <input> being edited by the user!
    const active = document.activeElement;
    if (active && (active.tagName === 'SELECT' || (active.tagName === 'INPUT' && (active.type === 'number' || active.type === 'text' || active.type === 'url' || active.type === 'email' || active.type === 'password')))) {
      return false;
    }
    const sd = S.parts.settings || {};
    const s = sd.settings || {};
    const mods = sd.modules || [];
    const codexTiers = sd.codexVisibleTiers || ['pro', 'plus', 'free', 'other'];
    const agyTiers = sd.agyVisibleTiers || ['ultra', 'pro', 'free', 'other'];
    const hiddenItems = s.hiddenDockItems || [];
    const palette = (s.backgroundPalette || 'midnight').toLowerCase();
    const agyGroup = s.antigravityPrimaryGroup || 'Gemini Models';
    const overrides = s.dockRingProviderWindowModes || {};
    const order = s.dockBlockOrder || ['accounts', 'router', 'system', 'rate'];
    const blockNames = zh() ? BLOCK_LABELS_ZH : BLOCK_LABELS_EN;
    const op = S.parts.operation || {};

    const scrollEl = $('s-scroll');
    const prevScroll = scrollEl ? scrollEl.scrollTop : 0;

    const dockCard = $('s-dock-card');
    if (dockCard) {
      const detectedAgy = sd.agyDetectedGroups || [];
      const agyOpts = ['auto', 'Gemini Models', 'Claude/GPT', 'Argon', ...detectedAgy, agyGroup, 'All']
        .filter((v, idx, arr) => v && arr.findIndex(x => x.toLowerCase() === v.toLowerCase()) === idx);
      setHtml(dockCard, `
        ${sd.settingsWriteProtected ? uiBanner('danger', `⚠ ${t('检测到原 settings.json 损坏或版本更高，已自动备份并进入只读保护，修改不会被写回磁盘。', 'Original settings.json was unreadable or newer schema; backed up and write-protected.')}`) : ''}
        <div class="card-title">${t('外观与任务栏 Dock', 'Appearance & Taskbar Dock')}</div>
        <div class="setting-row"><span>${t('嵌入任务栏', 'Embed in taskbar')}</span>
          <input type="checkbox" ${s.embedInTaskbar ? 'checked' : ''} data-set-bool="embedInTaskbar"></div>
        <div class="setting-row"><span>${t('停靠任务栏（拖动左侧手柄或空白处可整体移动/悬浮）', 'Dock to taskbar (drag left grip or frame to move/float)')}</span>
          <input type="checkbox" ${s.taskbarDocked !== false ? 'checked' : ''} data-set-bool="taskbarDocked"></div>
        <div class="setting-row"><span>${t('显示任务栏额度环', 'Show taskbar quota rings')}</span>
          <input type="checkbox" ${s.useTaskbarRings !== false ? 'checked' : ''} data-set-bool="useTaskbarRings"></div>
        <div class="setting-row"><span>${t('精简模式（仅保留总吞吐与 Router）', 'Compact mode (rate & Router only)')}</span>
          <input type="checkbox" ${s.miniProviderAreaCollapsed ? 'checked' : ''} data-set-bool="miniProviderAreaCollapsed"></div>
        <div class="setting-row"><span>${t('Claude OAuth 自动续期', 'Auto-refresh Claude OAuth')}</span>
          <input type="checkbox" ${s.autoRefreshClaudeOAuth ? 'checked' : ''} data-set-bool="autoRefreshClaudeOAuth"></div>
        <div class="setting-row"><span>${t('展开全部账号（关闭时仅显示在用账号，闲置账号收缩为 +N）', 'Expand all accounts (off = active only, idle collapsed to +N)')}</span>
          <input type="checkbox" ${s.glassDockExpanded ? 'checked' : ''} data-set-bool="glassDockExpanded"></div>
        <div class="setting-row"><span>${t('任务栏最多显示额度环数', 'Max visible taskbar rings')}</span>
          <input class="input-num" type="number" min="1" max="12" value="${s.glassDockMaxRings ?? 6}" data-set="glassDockMaxRings"></div>
        <div class="setting-row"><span>${t('任务栏主题色板', 'Taskbar palette')}</span>
          <select data-set="backgroundPalette">
            ${['midnight', 'navy', 'plum', 'graphite', 'slate', 'obsidian', 'frost'].map(p => `<option value="${p}" ${palette === p ? 'selected' : ''}>${p[0].toUpperCase() + p.slice(1)}</option>`).join('')}
          </select></div>
        <div class="setting-row"><span>${t('默认额度环窗口', 'Default ring window')}</span>
          <select data-set="dockRingWindowMode">
            <option value="smart" ${s.dockRingWindowMode === 'smart' ? 'selected' : ''}>Smart</option>
            <option value="5h" ${s.dockRingWindowMode === '5h' ? 'selected' : ''}>5h</option>
            <option value="7d" ${s.dockRingWindowMode === '7d' ? 'selected' : ''}>7d</option>
          </select></div>
        <div class="setting-row">
          <span>${t('各提供商独立窗口覆盖', 'Per-provider ring window')}</span>
          <div class="override-grid">
            ${RING_OVERRIDE_PROVS.map(([pid, lbl]) => {
              const cur = overrides[pid] || 'default';
              return `<label class="override-item"><span>${lbl}</span><select data-prov-win="${pid}">
                <option value="default" ${cur === 'default' ? 'selected' : ''}>${t('默认', 'Default')}</option>
                <option value="smart" ${cur === 'smart' ? 'selected' : ''}>Smart</option>
                <option value="5h" ${cur === '5h' ? 'selected' : ''}>5h</option>
                <option value="7d" ${cur === '7d' ? 'selected' : ''}>7d</option>
              </select></label>`;
            }).join('')}
          </div>
        </div>
        <div class="setting-row"><span>${t('Antigravity 主额度分组', 'Antigravity primary group')}</span>
          <select data-set="antigravityPrimaryGroup">
            ${agyOpts.map(opt => {
              const lbl = opt === 'auto' ? t('自动（优先 Argon/Gemini）', 'Auto (Argon/Gemini)')
                : opt === 'All' ? t('全部（取最低余量）', 'All (lowest)')
                : opt;
              return `<option value="${esc(opt)}" ${agyGroup.toLowerCase() === opt.toLowerCase() ? 'selected' : ''}>${esc(lbl)}</option>`;
            }).join('')}
          </select></div>
        <div class="setting-row">
          <span>${t('任务栏区块顺序（也可直接在任务栏左键拖动各模块换位）', 'Dock block order (or left-drag blocks directly on the dock)')}</span>
          <div class="block-order-row">
            ${order.map((blk, i) => `<span class="order-chip">
              ${i > 0 ? `<button class="ord-btn" data-move-blk="${esc(blk)}" data-move-before="${esc(order[i - 1])}" title="${t('左移', 'Move left')}">‹</button>` : ''}
              <span>${esc(blockNames[blk] || blk)}</span>
              ${i < order.length - 1 ? `<button class="ord-btn" data-move-blk="${esc(blk)}" data-move-before="${esc(order[i + 2] || '')}" title="${t('右移', 'Move right')}">›</button>` : ''}
            </span>`).join('')}
          </div>
        </div>
        <div class="setting-row">
          <span>${t('Codex 任务栏显示档位', 'Codex taskbar tiers')}</span>
          <div class="tier-checks" data-tier-group="codex">
            ${CODEX_TIERS.map(([k, lbl]) => `<label class="tier-opt"><input type="checkbox" value="${k}" ${codexTiers.includes(k) ? 'checked' : ''} data-tier-prov="codex"> ${lbl}</label>`).join('')}
          </div>
        </div>
        <div class="setting-row">
          <span>${t('Antigravity 任务栏显示档位', 'Antigravity taskbar tiers')}</span>
          <div class="tier-checks" data-tier-group="antigravity">
            ${AGY_TIERS.map(([k, lbl]) => `<label class="tier-opt"><input type="checkbox" value="${k}" ${agyTiers.includes(k) ? 'checked' : ''} data-tier-prov="antigravity"> ${lbl}</label>`).join('')}
          </div>
        </div>
        ${hiddenItems.length > 0 ? `<div class="setting-row">
          <span>${t('已隐藏任务栏项', 'Hidden dock items')} (${hiddenItems.length})</span>
          <button class="btn" data-act="clearHiddenItems">${t('恢复全部隐藏项', 'Restore all hidden')}</button>
        </div>` : ''}
      `);
    }

    const genCard = $('s-general-card');
    if (genCard) {
      const isEnLocale = (s.locale || '').toLowerCase().startsWith('en');
      setHtml(genCard, `
        <div class="card-title">${t('常规设置', 'General')}</div>
        <div class="setting-row"><span>${t('界面语言', 'Language')}</span>
          <select data-set="locale"><option value="zh-CN" ${!isEnLocale ? 'selected' : ''}>简体中文</option><option value="en-US" ${isEnLocale ? 'selected' : ''}>English</option></select></div>
        <div class="setting-row"><span>${t('刷新间隔（分钟）', 'Refresh interval (min)')}</span>
          <input class="input-num" type="number" min="1" max="60" value="${s.refreshMinutes ?? 5}" data-set="refreshMinutes"></div>
        <div class="setting-row"><span>${t('启用额度里程碑提醒（25% / 50% / 75% / 90% / 100%）', 'Enable quota milestone alerts (25%/50%/75%/90%/100%)')}</span>
          <input type="checkbox" ${s.enableAlerts ? 'checked' : ''} data-set-bool="enableAlerts"></div>
        <div class="setting-row"><span>${t('启用界面动效与过渡', 'Enable UI animations')}</span>
          <input type="checkbox" ${s.enableAnimations !== false ? 'checked' : ''} data-set-bool="enableAnimations"></div>
        <div class="setting-row"><span>${t('面板使用浅色外观', 'Light panel theme')}</span>
          <input type="checkbox" ${s.usageBoardLightTheme ? 'checked' : ''} data-set-bool="usageBoardLightTheme"></div>
        <div class="setting-row"><span>${t('开机自动启动', 'Launch at login')}</span>
          <input type="checkbox" ${s.openAtLogin ? 'checked' : ''} data-set-bool="openAtLogin"></div>
      `);
    }

    const forecastCard = $('s-forecast-card');
    if (forecastCard) {
      const rfMod = mods.find(m => m.id === 'zgstokenbar.monitor.reset-forecast');
      const rfOn = !!rfMod?.enabled;
      const rfMode = s.resetForecastMode || 'auto';
      const rfUrl = s.resetForecastFeedUrl || '';
      const rfPoll = s.resetForecastPollMinutes ?? 5;
      const rfAlerts = s.resetForecastAlerts !== false;
      setHtml(forecastCard, `
        <div class="card-head">
          <span class="card-title">${t('官方重置预告（Codex / AGY）', 'Official Reset Forecast (Codex / AGY)')}</span>
          <button class="tiny-btn" data-act="refreshResetForecast" ${op.forecastBusy ? 'disabled' : ''}>${op.forecastBusy ? t('检测中...', 'Testing...') : t('立即拉取 / 测试', 'Fetch / Test')}</button>
        </div>
        <div class="card-sub">${t('支持自建只读 JSON 快照与公开结构化源（codex-resets.com / nextreset.org），关闭时不发起任何网络请求', 'Supports custom read-only JSON snapshots and public feeds (codex-resets.com / nextreset.org); makes zero requests when off')}</div>
        <div class="setting-row"><span>${t('启用官方重置预告', 'Enable official reset forecast')}</span>
          <input type="checkbox" ${rfOn ? 'checked' : ''} data-mod="zgstokenbar.monitor.reset-forecast"></div>
        <div class="setting-row"><span>${t('数据源策略', 'Source mode')}</span>
          <select data-set="resetForecastMode">
            <option value="auto" ${rfMode === 'auto' ? 'selected' : ''}>${t('自动（优先自建源，异常回退公开源）', 'Auto (custom first, public fallback)')}</option>
            <option value="custom" ${rfMode === 'custom' ? 'selected' : ''}>${t('仅自定义只读 JSON 源', 'Custom JSON feed only')}</option>
            <option value="public" ${rfMode === 'public' ? 'selected' : ''}>${t('仅公开结构化源', 'Public structured feeds only')}</option>
            <option value="off" ${rfMode === 'off' ? 'selected' : ''}>${t('关闭', 'Off')}</option>
          </select></div>
        <div class="setting-row">
          <span>${t('自定义快照 URL（可选，仅存本机）', 'Custom feed URL (optional, local only)')}</span>
          <div class="rf-url-row">
            <input class="input-text" id="rf-url-input" type="url" placeholder="https://.../reset-forecast.json" value="${esc(rfUrl)}">
            <button class="tiny-btn" data-act="saveForecastUrl">${t('保存', 'Save')}</button>
          </div>
        </div>
        <div class="setting-row"><span>${t('轮询间隔（分钟）', 'Poll interval (min)')}</span>
          <input class="input-num" type="number" min="1" max="60" value="${rfPoll}" data-set="resetForecastPollMinutes"></div>
        <div class="setting-row"><span>${t('收到新官方重置预告时弹出系统通知', 'Show tray notification on new official reset notice')}</span>
          <input type="checkbox" ${rfAlerts ? 'checked' : ''} data-set-bool="resetForecastAlerts"></div>
      `);
    }

    const mailCard = $('s-mailsync-card');
    if (mailCard) {
      const ms = sd.mailSync || {};
      const msAccounts = ms.accounts || [];
      const msState = ms.state || {};
      const msEnabled = s.mailSyncEnabled === true;
      const msPoll = s.mailSyncPollMinutes ?? 60;
      const msBusy = !!op.mailSyncBusy;
      const statusText = msState.lastError
        ? `<span class="danger">${esc(msState.lastError)}</span>`
        : msState.lastSyncAt
          ? `<span class="muted">${t('上次同步', 'Last sync')} ${fmtLocalShort(msState.lastSyncAt)} · ${t('检查', 'checked')} ${msState.lastCheckedMessages ?? 0} · ${t('匹配', 'matched')} ${msState.lastMatchedEvents ?? 0} · ${t('更新', 'updated')} ${msState.lastUpdatedAccounts ?? 0}</span>`
          : `<span class="muted">${t('尚未同步（支持单主箱转发或多邮箱直连）', 'Not synced yet (supports 1 forwarded inbox or multiple mailboxes)')}</span>`;
      setHtml(mailCard, `
        <div class="card-head">
          <span class="card-title">${t('订阅邮件自动同步（IMAP 只读）', 'Subscription Mail Sync (Read-only IMAP)')}</span>
          <button class="tiny-btn" data-act="runMailSync" ${(msBusy || !ms.configured) ? 'disabled' : ''}>${msBusy ? t('同步中...', 'Syncing...') : t('立即同步', 'Sync Now')}</button>
        </div>
        <div class="card-sub">${t('自动读取 Google One / Google Play 续费与取消邮件更新 AGY 订阅日；自动走系统代理（免 TUN），凭据由 Windows DPAPI 加密', 'Reads Google One / Play renewal & cancel emails to update AGY dates; uses system proxy automatically (no TUN); credentials encrypted via DPAPI')}</div>
        <div class="setting-row"><span>${t('启用后台定时同步', 'Enable background mail sync')}</span>
          <input type="checkbox" ${msEnabled ? 'checked' : ''} data-set-bool="mailSyncEnabled"></div>
        <div class="setting-row"><span>${t('同步间隔（分钟）', 'Sync interval (min)')}</span>
          <input class="input-num" type="number" min="15" max="1440" value="${msPoll}" data-set="mailSyncPollMinutes"></div>
        <div class="setting-row"><span>${t('最近状态', 'Status')}</span><span class="text-xs">${statusText}</span></div>
        ${msAccounts.map(a => `<div class="setting-row">
          <div class="row-sm min-0"><b class="trunc">${esc(a.label)}</b><span class="badge">${esc(a.host)}:${esc(a.port)}</span><span class="muted text-xs">${esc(a.proxy)}</span></div>
          <button class="tiny-btn danger" data-remove-mail-acc="${esc(a.id)}">${t('移除', 'Remove')}</button>
        </div>`).join('')}
        <div class="setting-row">
          <span>${t('添加 / 更新邮箱', 'Add / update mailbox')}</span>
          <div class="rf-url-row">
            <input class="input-text" id="ms-email" type="email" placeholder="you@gmail.com">
            <input class="input-text" id="ms-password" type="password" placeholder="${t('16 位应用专用密码', 'App Password')}">
          </div>
        </div>
        <div class="setting-row">
          <span>${t('IMAP 主机 / 代理（可选）', 'IMAP host / proxy (optional)')}</span>
          <div class="rf-url-row">
            <input class="input-text" id="ms-host" type="text" placeholder="${t('自动识别（如 imap.gmail.com）', 'Auto (e.g. imap.gmail.com)')}">
            <select id="ms-proxy">
              <option value="auto">${t('自动系统代理', 'Auto system proxy')}</option>
              <option value="direct">${t('直连（不走代理）', 'Direct')}</option>
            </select>
            <button class="tiny-btn" data-act="saveMailSyncAccount">${t('保存并同步', 'Save & Sync')}</button>
          </div>
        </div>
      `);
    }

    const modCard = $('s-modules-card');
    if (modCard) {
      setHtml(modCard, `
        <div class="card-head">
          <span class="card-title">${t('数据模块与提供商开关', 'Modules & Providers')} (${mods.length})</span>
          <button class="btn primary" data-act="syncCockpit" ${op.syncBusy ? 'disabled' : ''}>${op.syncBusy ? t('导入验证中...', 'Importing...') : t('从 Cockpit 导入并验证', 'Import & Verify from Cockpit')}</button>
        </div>
        ${mods.map(m => `<div class="setting-row">
          <div><b>${esc(m.displayName)}</b> <span class="muted text-xs">${esc(m.id)}</span></div>
          <input type="checkbox" ${m.enabled ? 'checked' : ''} data-mod="${esc(m.id)}">
        </div>`).join('')}
      `);
    }

    const aboutCard = $('s-about-card');
    if (aboutCard) {
      const upd = sd.availableUpdate || null;
      setHtml(aboutCard, `
        <div class="card-head">
          <span class="card-title">${t('关于', 'About')}</span>
          <span class="card-sub">ZGSTokenBar v${esc(S.version)} · Rust + Win32/D2D + WebView2</span>
        </div>
        ${upd ? `<div class="setting-row">
          <div><b>${t('发现新版本', 'Update available')} ${esc(upd.tagName || upd.version || '')}</b> <span class="muted text-xs">${t('GitHub Release 官方安装包', 'Official GitHub Release')}</span></div>
          <button class="btn primary" data-act="openUpdateUrl">${t('查看更新', 'View release')}</button>
        </div>` : ''}
        <div class="card-head">
          <span class="card-sub selectable">${esc(S.dataDirectory)}</span>
          <button class="btn" data-act="quitApp">${t('退出应用', 'Quit')}</button>
        </div>
      `);
    }

    patchAccounts();
    if (scrollEl) scrollEl.scrollTop = prevScroll;
    return true;
  }

  function patchAccounts() {
    renderModal();
    if (S.mountedView !== 'settings') return;
    const acc = S.parts.accounts || {};
    const list = acc.codexAccounts || [];
    const card = $('s-codex-card');
    if (!card) return;
    setHtml(card, `
      <div class="card-head">
        <span class="card-title">${t('已导入 / 同步的 Codex 账号', 'Imported Codex Accounts')} (${acc.codexAccountsTotal ?? list.length})</span>
        <button class="btn" data-act="pickCodexImportFiles">${t('导入 JSON 备份...', 'Import JSON...')}</button>
      </div>
      <div class="card-sub">${t('凭据使用本机 Windows DPAPI 加密存储，面板仅展示脱敏标签', 'Credentials encrypted via Windows DPAPI')}</div>
      ${list.length === 0
        ? uiEmpty(t('暂无额外 Codex 账号，点击上方「导入 JSON 备份」或「同步 Cockpit」添加', 'No extra Codex accounts yet'))
        : list.map(a => {
            const confirming = S.confirmRemoveId === a.id;
            return `<div class="setting-row">
              <div class="row-sm min-0"><b class="trunc">${esc(a.label)}</b>${a.plan ? `<span class="badge">${esc(a.plan)}</span>` : ''}<span class="muted text-xs">${esc(a.source || '')}</span></div>
              <div class="row-sm shrink-0">
                ${confirming
                  ? `<button class="tiny-btn danger" data-confirm-remove="${esc(a.id)}">${t('确认移除', 'Confirm')}</button><button class="tiny-btn" data-act="cancelRemove">${t('取消', 'Cancel')}</button>`
                  : `<button class="tiny-btn danger" data-ask-remove="${esc(a.id)}">${t('移除', 'Remove')}</button>`}
              </div>
            </div>`;
          }).join('')}
    `);
  }

  function patchOperation() {
    const op = S.parts.operation || {};
    if (op.id && op.id !== S.lastOpId) {
      S.lastOpId = op.id;
      if (op.message) showToast(op.status, op.message);
    }
  }

  function flushDirty() {
    S.rafId = 0;
    if (!S.initialized) return;
    syncTopbarControls();
    const viewChanged = S.mountedView !== S.view;
    if (viewChanged) {
      S.modalJson = null;
      S.confirmRemoveId = '';
      mountShell(S.view);
      renderModal();
      S.dirty.add('live');
      S.dirty.add('ledger');
      S.dirty.add('quota');
      S.dirty.add('router');
      S.dirty.add('settings');
      S.dirty.add('accounts');
      S.dirty.add('operation');
    }
    if (S.dirty.has('operation')) patchOperation();
    if (S.dirty.has('live')) patchUsageLive();
    if (S.dirty.has('ledger')) patchUsageLedger();
    if (S.dirty.has('quota') || ((S.dirty.has('settings') || S.dirty.has('operation')) && S.mountedView === 'quota')) patchQuota();
    if (S.dirty.has('router')) patchRouter();
    const patchedSettings = (S.dirty.has('settings') || (S.dirty.has('operation') && S.mountedView === 'settings'))
      ? patchSettings()
      : false;
    if (S.dirty.has('accounts') && !patchedSettings) patchAccounts();
    S.dirty.clear();
  }

  function scheduleFlush() {
    if (!S.rafId) S.rafId = requestAnimationFrame(flushDirty);
  }

  function applyMessage(msg) {
    if (!msg || typeof msg !== 'object') return;
    S.initialized = true;
    if (msg.version) S.version = msg.version;
    if (msg.dataDirectory) S.dataDirectory = msg.dataDirectory;
    if (msg.view) S.view = msg.view;
    if (typeof msg.pinned === 'boolean') S.pinned = msg.pinned;

    const parts = msg.parts || {};
    for (const [k, part] of Object.entries(parts)) {
      if (!part) continue;
      if (msg.type !== 'snapshot' && part.rev <= (S.revs[k] ?? -1)) continue;
      S.revs[k] = part.rev;
      S.parts[k] = part.value;
      S.dirty.add(k);
    }

    if (parts.router && S.parts.router) {
      const rd = S.parts.router;
      if (rd.projectKey) S.routerProject = rd.projectKey;
      if (typeof rd.slotId === 'string') S.routerSlot = rd.slotId;
      S.routerOffset = rd.historyOffset ?? 0;
      S.routerCategory = rd.historyCategory || 'all';
      S.routerOutcome = rd.historyOutcome || 'all';
      if (typeof rd.historyMode === 'boolean') S.routerHistoryMode = rd.historyMode;
    }

    const s = parts.settings ? S.parts.settings?.settings : null;
    if (s) {
      const prevLocale = S.locale;
      S.locale = s.locale || 'zh-CN';
      S.light = !!s.usageBoardLightTheme;
      S.noAnim = s.enableAnimations === false;
      if (s.usageBreakdownPeriod) S.period = s.usageBreakdownPeriod;
      if (s.usageActivityGrain) S.grain = s.usageActivityGrain;
      if (s.routerHistoryScope) S.routerScope = s.routerHistoryScope;
      if ('usageSelectedProvider' in s) {
        if (S.selectedProvider !== (s.usageSelectedProvider || '')) S.modelFilter = '';
        S.selectedProvider = s.usageSelectedProvider || '';
      }
      S.dirty.add('live');
      S.dirty.add('ledger');
      if (prevLocale !== S.locale && S.mountedView) {
        // Locale toggled: remount shell cleanly once
        S.mountedView = '';
      }
    }
    scheduleFlush();
  }

  // ═══════════════════════════════════════════════════════════════════════
  // EVENT DELEGATION (Works seamlessly across surgical DOM updates!)
  // ═══════════════════════════════════════════════════════════════════════

  document.addEventListener('wheel', e => {
    const root = e.target.closest('#r-scroll');
    const rd = S.parts.router;
    if (!root || !S.routerHistoryMode || !rd || rd.historyLoading || S.pendingPage || !e.deltaY) return;
    const down = e.deltaY > 0;
    const off = rd.historyOffset || 0;
    if (down ? root.scrollTop + root.clientHeight < root.scrollHeight - 1 || off + 50 >= rd.historyTotal
             : root.scrollTop > 0 || !off) return;
    e.preventDefault();
    S.pendingPage = down ? 1 : -1;
    S.routerOffset = Math.max(0, off + 50 * S.pendingPage);
    post('setRouterFilters', { offset: S.routerOffset });
  }, { passive: false });

  document.addEventListener('dragstart', e => {
    const el = e.target.closest('#u-scope-pills [data-scope]');
    if (el?.dataset.scope) e.dataTransfer.setData('application/x-zgs-scope', el.dataset.scope);
  });
  document.addEventListener('dragover', e => {
    if (e.target.closest('#u-scope-pills [draggable=true]')) e.preventDefault();
  });
  document.addEventListener('drop', e => {
    const el = e.target.closest('#u-scope-pills [draggable=true]');
    if (!el) return;
    e.preventDefault();
    const from = e.dataTransfer.getData('application/x-zgs-scope');
    const order = [...el.parentNode.querySelectorAll('[draggable=true]')]
      .sort((a,b) => a.offsetLeft - b.offsetLeft).map(b => b.dataset.scope);
    if (!order.includes(from) || from === el.dataset.scope) return;
    const target = order.indexOf(el.dataset.scope);
    order.splice(order.indexOf(from), 1);
    order.splice(target, 0, from);
    post('setPref', { key: 'usageProviderOrder', value: order });
  });
  document.addEventListener('click', e => {
    const fold = e.target.closest('[data-fold-ledger]');
    if (fold) {
      const chosen = new Set(S.parts.settings?.settings?.usageBoardCollapsedLedgers || []);
      const id = fold.dataset.foldLedger;
      if (!chosen.delete(id)) chosen.add(id);
      post('setPref', { key: 'usageBoardCollapsedLedgers', value: [...chosen] });
      return;
    }
    // Backdrop click to close modal (without inline stopPropagation breaking child clicks!)
    if (e.target && e.target.dataset && e.target.dataset.modalBg) {
      if (e.target.dataset.modalBg === 'import') post('cancelCodexImport');
      else if (e.target.dataset.modalBg === 'subedit') { S.subEdit = null; renderModal(); }
      else if (e.target.dataset.modalBg === 'rconfirm') { S.routerConfirm = null; renderModal(); }
      else { S.modalRecord = null; S.modalJson = null; S.copyStatus = ''; renderModal(); }
      return;
    }

    const el = e.target.closest('[data-notice-url],[data-model-key],[data-rctrl],[data-rcat],[data-rpage],[data-scope],[data-period],[data-grain],[data-nav],[data-act],[data-rjson],[data-qfilter],[data-toggle-hide],[data-edit-sub],[data-rproj],[data-rslot],[data-rscope],[data-rmode],[data-ask-remove],[data-confirm-remove],[data-remove-mail-acc],[data-move-blk],[data-tkey]');
    if (!el) return;

    if (el.dataset.noticeUrl) {
      e.stopPropagation();
      post('openNoticeUrl', { url: el.dataset.noticeUrl });
      return;
    }

    if (el.dataset.rctrl) {
      e.stopPropagation();
      if (!S.pinned) {
        showToast('error', t('请先固定面板后再执行控制操作', 'Pin panel before control'));
        return;
      }
      const act = el.dataset.rctrl;
      const pk = el.dataset.rctrlProj || '';
      const reqId = el.dataset.rctrlReq || '';
      const qv = el.dataset.rctrlQv || null;
      const lbl = el.dataset.rctrlLbl || reqId;
      const actName = act === 'move' ? t('调整队列至第 ', 'Move to ') + el.dataset.pos
        : act === 'release' ? t('复检清理', 'Recheck cleanup')
        : act === 'stop' ? t('停止并收尾', 'Stop and clean up') : t('取消任务', 'Cancel task');
      S.routerConfirm = {
        controlAction: act === 'cancel_queued' ? 'cancel' : act,
        projectKey: pk,
        requestId: reqId,
        queueVersion: qv,
        instanceId: S.parts.router?.router?.instanceId,
        queuedOnly: act === 'cancel_queued',
        position: act === 'move' ? Number(el.dataset.pos) : null,
        summary: `${actName}：${lbl}`,
      };
      renderModal();
      return;
    } else if (el.dataset.rcat) {
      S.routerHistoryMode = true;
      S.routerCategory = el.dataset.rcat;
      S.routerOffset = 0;
      post('setRouterViewMode', { historyMode: true });
      post('setRouterFilters', { category: S.routerCategory, offset: 0 });
      S.dirty.add('router'); scheduleFlush();
      return;
    } else if (el.dataset.rpage) {
      const nextOff = el.dataset.rpage === 'prev' ? Math.max(0, S.routerOffset - 50) : S.routerOffset + 50;
      S.pendingPage = nextOff > S.routerOffset ? 1 : -1;
      S.routerOffset = nextOff;
      post('setRouterFilters', { offset: nextOff });
      S.dirty.add('router'); scheduleFlush();
      return;
    }

    if (el.dataset.modelKey) {
      S.modelFilter = S.modelFilter === el.dataset.modelKey ? '' : el.dataset.modelKey;
      S.dirty.add('live'); scheduleFlush();
    } else if (el.dataset.scope !== undefined) {
      S.modelFilter = '';
      S.selectedProvider = el.dataset.scope;
      post('setPref', { key: 'usageSelectedProvider', value: S.selectedProvider });
      S.dirty.add('live'); S.dirty.add('ledger'); scheduleFlush();
    } else if (el.dataset.period) {
      S.period = el.dataset.period;
      post('setPref', { key: 'usageBreakdownPeriod', value: S.period });
      S.dirty.add('ledger'); scheduleFlush();
    } else if (el.dataset.grain) {
      S.grain = el.dataset.grain;
      post('setPref', { key: 'usageActivityGrain', value: S.grain });
      S.dirty.add('ledger'); scheduleFlush();
    } else if (el.dataset.qfilter) {
      S.quotaFilter = el.dataset.qfilter;
      S.dirty.add('quota'); scheduleFlush();
    } else if (el.dataset.toggleHide) {
      post('toggleHideCard', {
        dockId: el.dataset.toggleHide,
        cardKey: el.dataset.cardKey || '',
        provider: el.dataset.provider || '',
        hidden: el.dataset.nextHidden === '1',
      });
    } else if (el.dataset.editSub) {
      const qData = S.parts.quota || {};
      const card = (qData.quota?.cards || []).find(x => x.key === el.dataset.editSub);
      if (card) {
        const cm = qData.cardMeta?.[card.key] || {};
        const ms = cm.manualSubscription || null;
        const initDate = ms?.activeUntil ? String(ms.activeUntil).slice(0, 10) : '';
        S.subEdit = {
          cardKey: card.key,
          provider: card.provider,
          selector: card.selector || null,
          identityHash: card.identityHash || null,
          existingKey: ms?.key || null,
          label: card.accountHint || card.label,
          badge: card.badge || '',
          activeUntil: initDate,
          renewCycle: ms?.renewCycle || 'monthly',
          hasExisting: !!ms,
        };
        renderModal();
      }
    } else if (el.dataset.askRemove) {
      S.confirmRemoveId = el.dataset.askRemove;
      patchAccounts();
    } else if (el.dataset.confirmRemove) {
      const id = el.dataset.confirmRemove;
      S.confirmRemoveId = '';
      patchAccounts();
      post('removeCodexAccount', { id });
    } else if (el.dataset.removeMailAcc) {
      post('removeMailSyncAccount', { id: el.dataset.removeMailAcc });
    } else if (el.dataset.moveBlk) {
      post('moveBlock', { blockId: el.dataset.moveBlk, beforeBlockId: el.dataset.moveBefore || null });
    } else if (el.dataset.rproj !== undefined) {
      S.routerProject = el.dataset.rproj;
      S.routerSlot = '';
      post('selectRouterProject', { projectKey: S.routerProject });
      S.dirty.add('router'); scheduleFlush();
    } else if (el.dataset.rslot !== undefined) {
      S.routerSlot = S.routerSlot === el.dataset.rslot ? '' : el.dataset.rslot;
      post('selectRouterSlot', { slotId: S.routerSlot });
      S.dirty.add('router'); scheduleFlush();
    } else if (el.dataset.rscope) {
      S.routerScope = el.dataset.rscope;
      post('setPref', { key: 'routerHistoryScope', value: S.routerScope });
      S.dirty.add('router'); scheduleFlush();
    } else if (el.dataset.rmode) {
      const hm = el.dataset.rmode === 'history';
      S.routerHistoryMode = hm;
      post('setRouterViewMode', { historyMode: hm });
      S.dirty.add('router'); scheduleFlush();
    } else if (el.dataset.nav) {
      if (S.view === el.dataset.nav) return;
      S.view = el.dataset.nav;
      S.pinned = true;
      post('navigate', { view: S.view });
      scheduleFlush();
    } else if (el.dataset.rjson !== undefined) {
      const rec = S._lastRouterRecords?.[Number(el.dataset.rjson)];
      if (rec) {
        S.modalRecord = rec;
        S.modalJson = JSON.stringify(rec, null, 2);
        S.copyStatus = '';
        renderModal();
      }
    } else if (el.dataset.act) {
      const a = el.dataset.act;
      if (a === 'toggleTheme') { S.light = !S.light; post('setPref', { key: 'usageBoardLightTheme', value: S.light }); syncTopbarControls(); }
      else if (a === 'togglePin') { S.pinned = !S.pinned; post('setPinned', { pinned: S.pinned }); syncTopbarControls(); S.dirty.add('router'); scheduleFlush(); }
      else if (a === 'toggleStrategy') { S.strategyExpanded = !S.strategyExpanded; S.dirty.add('quota'); scheduleFlush(); }
      else if (a === 'toggleForecastHistory') { S.forecastExpanded = !S.forecastExpanded; S.dirty.add('quota'); scheduleFlush(); }
      else if (a === 'saveForecastUrl') {
        const inp = $('rf-url-input');
        if (inp) {
          post('setSetting', { key: 'resetForecastFeedUrl', value: inp.value.trim() });
        }
      }
      else if (a === 'saveMailSyncAccount') {
        const email = ($('ms-email')?.value || '').trim();
        const password = ($('ms-password')?.value || '').trim();
        const host = ($('ms-host')?.value || '').trim();
        const proxy = ($('ms-proxy')?.value || 'auto').trim();
        if (!email || !password) {
          showToast('error', t('请填写邮箱与应用专用密码', 'Enter email and App Password'));
          return;
        }
        if ($('ms-password')) $('ms-password').value = '';
        post('configureMailSync', { email, password, host: host || null, proxy });
      }
      else if (a === 'runMailSync') {
        post('runMailSync', { force: false });
      }
      else if (a === 'cancelRemove') { S.confirmRemoveId = ''; patchAccounts(); }
      else if (a === 'cancelSubEdit') { S.subEdit = null; renderModal(); }
      else if (a === 'saveSubEdit') {
        if (S.subEdit) {
          const dt = ($('sub-edit-date')?.value || '').trim();
          const cyc = ($('sub-edit-cycle')?.value || 'none').trim();
          if (!dt) { showToast('error', t('请选择订阅日期', 'Please select a date')); return; }
          const payload = { ...S.subEdit, activeUntil: dt, renewCycle: cyc };
          S.subEdit = null;
          renderModal();
          post('setAccountSubscription', payload);
        }
      }
      else if (a === 'clearSubEdit') {
        if (S.subEdit) {
          const payload = { ...S.subEdit };
          S.subEdit = null;
          renderModal();
          post('clearAccountSubscription', payload);
        }
      }
      else if (a === 'dismissToast') { S.toast = null; renderToast(); }
      else if (a === 'cancelRouterConfirm') { S.routerConfirm = null; renderModal(); }
      else if (a === 'confirmRouterControl') {
        if (S.routerConfirm) {
          const payload = S.routerConfirm;
          S.routerConfirm = null;
          renderModal();
          post('routerControl', payload);
        }
      }
      else if (a === 'exportRouterCsv') { post('exportRouterCsv', { projectKey: S.routerProject }); }
      else if (a === 'closeModal') { S.modalRecord = null; S.modalJson = null; S.copyStatus = ''; renderModal(); }
      else if (a === 'copyModal') {
        if (S.modalJson && navigator.clipboard) {
          navigator.clipboard.writeText(S.modalJson)
            .then(() => { S.copyStatus = t('已复制 ✓', 'Copied ✓'); renderModal(); showToast('success', t('已复制 JSON 到剪贴板', 'Copied JSON')); })
            .catch(() => { S.copyStatus = t('复制失败', 'Failed'); renderModal(); showToast('error', t('复制失败', 'Copy failed')); });
        }
      } else if (a === 'confirmCodexImportAll') {
        post('confirmCodexImport', { all: true, ids: [] });
      } else if (a === 'confirmCodexImportSelected') {
        const ids = Array.from(document.querySelectorAll('.imp-chk:checked')).map(i => i.value);
        if (ids.length === 0) { showToast('error', t('请至少勾选一个账号', 'Select at least one account')); return; }
        post('confirmCodexImport', { all: false, ids });
      } else {
        post(a);
      }
    } else if (el.dataset.tkey) {
      S.expandedTurnKey = S.expandedTurnKey === el.dataset.tkey ? '' : el.dataset.tkey;
      S.dirty.add('live'); scheduleFlush();
    }
  });

  function formatHeatHoverHtml(hc) {
    const hdate = hc.dataset.hdate || '';
    const val = Number(hc.dataset.hval || 0);
    const total = Number(hc.dataset.htotal != null ? hc.dataset.htotal : val);
    const scope = S.selectedProvider;
    const parts = (hc.dataset.hbreak || '')
      .split(',')
      .filter(Boolean)
      .map(item => {
        const [id, raw] = item.split(':');
        return { id, n: Number(raw || 0) };
      })
      .filter(p => p.n > 0);
    const main = scope
      ? `<b>${esc(hdate)}</b> · ${esc(PROV_NAMES[scope] || scope)} <b class="heat-tot">${fmtTok(val)}</b> <span class="muted">/ ${t('总计', 'Total')} ${fmtTok(total)}</span>`
      : `<b>${esc(hdate)}</b> · ${t('总计', 'Total')} <b class="heat-tot">${fmtTok(total)}</b>`;
    const chips = !scope && parts.length > 0
      ? `<span class="heat-break">${parts.map(p => `<span class="heat-chip"><span class="dot" style="background:${PROV_COLORS[p.id] || DEFAULT_ACCENT}"></span>${esc(PROV_NAMES[p.id] || p.id)} ${fmtTok(p.n)}</span>`).join('')}</span>`
      : '';
    return `<span class="heat-main">${main}</span>${chips}`;
  }

  document.addEventListener('mouseover', e => {
    const hc = e.target.closest('.hcell,.wbar-col,.dbar-item');
    if (hc) {
      clearTimeout(S._heatLeaveTimer);
      S._heatLeaveTimer = 0;
      const tip = $('u-heat-tip');
      if (tip) {
        tip.dataset.hovering = '1';
        if (tip.classList) tip.classList.add('active');
        setHtml(tip, formatHeatHoverHtml(hc));
      }
    }
  });

  document.addEventListener('mouseout', e => {
    const hc = e.target.closest('.hcell,.wbar-col,.dbar-item');
    if (hc && !hc.contains(e.relatedTarget)) {
      // If pointer moved directly into another cell, keep hovering seamlessly with ZERO flash!
      if (e.relatedTarget && e.relatedTarget.closest && e.relatedTarget.closest('.hcell,.wbar-col,.dbar-item')) {
        return;
      }
      clearTimeout(S._heatLeaveTimer);
      // Short 55ms grace absorbs the 3px gap between adjacent heatmap cells so default text NEVER flashes in between!
      S._heatLeaveTimer = setTimeout(() => {
        S._heatLeaveTimer = 0;
        const tip = $('u-heat-tip');
        if (tip) {
          delete tip.dataset.hovering;
          if (tip.classList) tip.classList.remove('active');
          setHtml(tip, esc(S._defaultHeatTip || ''));
        }
      }, 55);
    }
  });

  document.addEventListener('input', e => {
    if (e.target.id === 'sessSearch') { S.search = e.target.value; S.modelFilter = ''; S.dirty.add('live'); scheduleFlush(); }
    if (e.target.id === 'routerSearch') { S.routerSearch = e.target.value;
      S.routerOffset = 0;
      clearTimeout(S.searchTimer);
      S.searchTimer = setTimeout(() => post('setRouterFilters', { query: S.routerSearch, offset: 0 }), 160);
      S.dirty.add('router'); scheduleFlush(); }
  });

  document.addEventListener('change', e => {
    const tgt = e.target;
    if (tgt.dataset.tierProv) {
      const prov = tgt.dataset.tierProv;
      const group = document.querySelector(`[data-tier-group="${prov}"]`);
      if (group) {
        const tiers = Array.from(group.querySelectorAll('input[type="checkbox"]:checked')).map(i => i.value);
        post('setTiers', { provider: prov, tiers });
      }
    } else if (tgt.dataset.provWin) {
      post('setProviderRingWindow', { provider: tgt.dataset.provWin, mode: tgt.value });
    } else if (tgt.dataset.set) {
      const v = tgt.type === 'number' ? Number(tgt.value) : tgt.value;
      post('setSetting', { key: tgt.dataset.set, value: v });
    } else if (tgt.dataset.setBool) {
      if (tgt.dataset.setBool === 'usageBoardLightTheme') { S.light = tgt.checked; syncTopbarControls(); }
      if (tgt.dataset.setBool === 'enableAnimations') { S.noAnim = !tgt.checked; syncTopbarControls(); }
      post('setSetting', { key: tgt.dataset.setBool, value: tgt.checked });
    } else if (tgt.dataset.rfilter) {
      if (tgt.dataset.rfilter === 'category') S.routerCategory = tgt.value;
      if (tgt.dataset.rfilter === 'outcome') S.routerOutcome = tgt.value;
      S.routerOffset = 0;
      post('setRouterFilters', { category: S.routerCategory, outcome: S.routerOutcome, offset: 0 });
      S.dirty.add('router'); scheduleFlush();
    } else if (tgt.dataset.mod) {
      post('setModule', { id: tgt.dataset.mod, enabled: tgt.checked });
    }
  });

  document.addEventListener('keydown', e => {
    if (e.key === 'Escape') {
      const imp = S.parts.accounts?.importPreview;
      if (imp && imp.open) { post('cancelCodexImport'); }
      else if (S.subEdit) { S.subEdit = null; renderModal(); }
      else if (S.routerConfirm) { S.routerConfirm = null; renderModal(); }
      else if (S.modalJson != null) { S.modalRecord = null; S.modalJson = null; S.copyStatus = ''; renderModal(); }
      else post('hide');
    }
  });

  if (window.chrome && window.chrome.webview) {
    window.chrome.webview.addEventListener('message', e => applyMessage(e.data));
  }
  // Keep global hook for Node simulation / fallback tests
  window.__ZGS_UPDATE__ = applyMessage;

  // Smooth 1s in-place clock ticker ONLY while Router live view is active (ZERO DOM rebuilds!)
  setInterval(() => {
    if (S.mountedView === 'router' && S.parts.router && S.modalJson == null) {
      tickRouterClocks();
    }
  }, 1000);

  post('ready');
})();
