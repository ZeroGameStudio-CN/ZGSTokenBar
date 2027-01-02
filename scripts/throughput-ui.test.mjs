import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';

test('usage chart, legend, and keyed session rows share display precision and provider scope', () => {
  const elements = new Map(['u-hero-num', 'u-rate-title', 'u-rate-legend', 'u-rate-rail', 'u-active-models']
    .map(id => [id, { dataset: {}, style: {} }]));
  const page = {
    document: {
      addEventListener() {}, querySelectorAll: () => [], getElementById: id => elements.get(id),
    },
    window: {}, setInterval() {},
  };
  const script = readFileSync('crates/zgs-app/src/ui/app.js', 'utf8');
  vm.runInNewContext(script.replace("post('ready');",
    'window.test = { S, patchUsageLive, renderSessionInner, reconcileSessionsList };'), page);
  const { S, patchUsageLive, renderSessionInner, reconcileSessionsList } = page.window.test;
  const p = {
    providerId: 'codex', displayName: 'Codex', windowTokS: 2.55, sharePercent: 25, sparkline60s: [0, 2.6],
    activeModels: [{ label: 'Astra', providerId: 'codex', count: 2, generating: 2, tools: 0 }],
  };
  const turn = { ...p, sessionId: 's', turnId: 't', phase: 'completed', title: 'Original' };
  S.mountedView = 'usage';
  S.parts.live = {
    liveRate: {
      totalTokS: 10.2,
      providers: [p],
      sparkline60s: [0, 10.2],
      activeModels: [
        { label: 'Astra', providerId: 'codex', count: 2, generating: 2, tools: 0 },
        { label: 'Neon', providerId: 'agy', count: 3, generating: 2, tools: 1 },
        { label: '<Carbon>', providerId: 'agy', count: 1, generating: 1, tools: 0 },
        { label: 'Pending', providerId: 'agy', count: 2, generating: 2, tools: 0, pending: true },
      ],
    },
  };
  patchUsageLive();
  assert.equal(elements.get('u-hero-num').textContent, '10.2');
  assert.equal(elements.get('u-active-models').style.display, '');
  assert.match(elements.get('u-active-models').innerHTML, /Astra.*×2/);
  assert.match(elements.get('u-active-models').innerHTML, /Neon.*×3/);
  assert.match(elements.get('u-active-models').innerHTML, /&lt;Carbon&gt;.*×1/);
  assert.match(elements.get('u-active-models').innerHTML, /active-model-pill pending.*待识别.*×2/);
  assert.match(elements.get('u-active-models').innerHTML, /待识别（AGY）：进行中 2/);
  S.selectedProvider = 'codex';
  patchUsageLive();
  assert.equal(elements.get('u-hero-num').textContent, '2.6');
  assert.match(elements.get('u-active-models').innerHTML, /Astra.*×2/);
  assert.doesNotMatch(elements.get('u-active-models').innerHTML, /Neon/);
  assert.match(elements.get('u-rate-legend').innerHTML, /Codex 2\.6/);
  assert.match(elements.get('u-rate-rail').innerHTML, /100\.0%/);
  assert.match(renderSessionInner(turn, false), /30s贡献 2\.6/);
  const row = { dataset: { tkey: 'codex:s:t' } };
  const list = { dataset: {}, children: [row], firstElementChild: row, querySelector: () => null };
  reconcileSessionsList(list, [turn]);
  turn.title = 'Changed';
  reconcileSessionsList(list, [turn]);
  assert.match(row.innerHTML, /Changed/);
  S.selectedProvider = '<offline>';
  patchUsageLive();
  assert.doesNotMatch(elements.get('u-rate-title').textContent, /undefined/);
  assert.match(elements.get('u-rate-legend').innerHTML, /&lt;offline&gt;/);
  assert.equal(elements.get('u-hero-num').textContent, '—');
  assert.equal(elements.get('u-active-models').style.display, 'none');
});

test('subscription badges retain reported zeroes, expiry and billing semantics', () => {
  const page = { document: { addEventListener() {} }, window: {}, setInterval() {} };
  const script = readFileSync('crates/zgs-app/src/ui/app.js', 'utf8');
  vm.runInNewContext(script.replace("post('ready');", 'window.badges = quotaBenefitBadges;'), page);
  const badges = page.window.badges({
    provider: 'codex', creditsBalance: 0, subscriptionActiveUntil: '2020-03-15T01:00:00Z',
    resetCards: { availableCount: 0, applicableCount: 0 },
    benefits: { billingEnd: '2027-03-16T03:00:00Z' },
  }).join(' ');
  assert.match(badges, /积分 0/);
  assert.match(badges, /订阅已到期 2020/);
  assert.match(badges, /计费周期 2027/);
  assert.match(badges, /重置卡 0 张/);
  const expCardBadges = page.window.badges({
    provider: 'codex',
    resetCards: { availableCount: 1, applicableCount: 1, nextExpiry: '2020-03-15T01:00:00Z' },
  }).join(' ');
  assert.match(expCardBadges, /重置卡 1 张.*待刷新/);
  assert.doesNotMatch(expCardBadges, /badge gen/);
  assert.equal(page.window.badges({ provider: 'codex' }).length, 0);
  assert.match(page.window.badges({ benefits: { creditsUnlimited: true } }).join(' '), /不限/);
  const codexNoRenew = page.window.badges({
    provider: 'codex',
    subscriptionActiveUntil: '2099-01-12T05:05:05Z',
    benefits: { subscriptionSource: 'provider', subscriptionWillRenew: false },
  }).join(' ');
  assert.match(codexNoRenew, /到期 2099\/01\/12 · 不续费/);
  const manualMonthly = page.window.badges({
    provider: 'antigravity',
    subscriptionActiveUntil: '2099-01-15T15:59:59Z',
    benefits: { subscriptionSource: 'manual', subscriptionRenewCycle: 'monthly', subscriptionWillRenew: true },
  }).join(' ');
  assert.match(manualMonthly, /续费 2099\/01\/15 · 手动按月/);
  const mailMonthly = page.window.badges({
    provider: 'antigravity',
    subscriptionActiveUntil: '2099-01-22T15:59:59Z',
    benefits: { subscriptionSource: 'mail-sync', subscriptionRenewCycle: 'monthly', subscriptionWillRenew: true },
  }).join(' ');
  assert.match(mailMonthly, /续费 2099\/01\/22 · 邮件按月/);
  const mailCanceled = page.window.badges({
    provider: 'antigravity',
    subscriptionActiveUntil: '2099-01-19T15:59:59Z',
    benefits: { subscriptionSource: 'mail-sync', subscriptionRenewCycle: 'none', subscriptionWillRenew: false },
  }).join(' ');
  assert.match(mailCanceled, /订阅至 2099\/01\/19 · 邮件同步/);
  const todayLocal = '2026-12-27';
  const nowLocal = (() => {
    const d = new Date();
    return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
  })();
  // Zero-arg `localDateStr()` fallback when `todayLocalDate` is omitted MUST still match today!
  assert.match(
    page.window.badges({
      provider: 'codex', accountTodayTokens: 831_150_000, accountTodayDate: nowLocal, accountTodaySource: 'local-jsonl',
    }).join(' '),
    /本账号今日 831\.15M tok/,
  );
  assert.match(
    page.window.badges({
      provider: 'codex', accountTodayTokens: 831_150_000, accountTodayDate: todayLocal, accountTodaySource: 'local-jsonl',
    }, todayLocal).join(' '),
    /本账号今日 831\.15M tok/,
  );
  assert.equal(
    page.window.badges({
      provider: 'codex', accountTodayTokens: 831_150_000, accountTodayDate: todayLocal,
    }, todayLocal).length,
    0,
  );
  assert.equal(
    page.window.badges({
      provider: 'codex', accountTodayTokens: 831_150_000, accountTodayDate: '2020-01-01', accountTodaySource: 'local-jsonl',
    }, todayLocal).length,
    0,
  );
});

function panelHarness(...ids) {
  const elements = new Map(ids.map(id => [id, {dataset: {}, style: {}, classList: { toggle() {} }}]));
  const page = {
    document: {addEventListener() {}, querySelectorAll: () => [], getElementById: id => elements.get(id)},
    window: {}, setInterval() {}, requestAnimationFrame(fn) {fn(); return 0;},
  };
  const source = readFileSync('crates/zgs-app/src/ui/app.js','utf8');
  vm.runInNewContext(source.replace("post('ready');", "window.panel = {S, patchRouter, patchUsageLedger, patchQuota};"), page);
  return { ...page.window.panel, elements, document: page.document };
}

test('router renders live queue rows, stale banner, Unity vs Godot today card, and Compute Center CTA in history mode', () => {
  const {S, patchRouter, elements} = panelHarness('r-history-card','r-queue-card','r-banner','r-occ-card','r-godot-section');
  S.mountedView = 'router';
  const queued = Array.from({length: 55}, (_, i) => ({slotId: i%2 ? 'v1':'v10', displayName: 'task-'+i}));
  S.parts.router = {
    todayDate: '2027-01-02',
    router: {
      available: true,
      verifyOverview: {queued},
      historyDays: [{date: '2027-01-02', total: 12, completed: 10, failed: 2, dispatchedCount: 12, occupiedSeconds: 600}],
      godotAdmission: {available: false, scope: 'v1', activeCount: 0, queuedCount: 0, active: [], queued: []},
      godotToday: {day: '2027-01-02', runs: 20, passed: 19, failed: 1, m5Runs: 16, localRuns: 4, occupiedSeconds: 240, avgExecSeconds: 12, medianExecSeconds: 18, verifyRuns: 15, verifyMedianExecSeconds: 10, m5VerifyRuns: 12, m5VerifyMedianSeconds: 8, recordRuns: 5, avgWaitSeconds: 0.2},
    },
  };
  patchRouter();
  assert.match(elements.get('r-queue-card').innerHTML, /task-54/);
  assert.match(elements.get('r-occ-card').innerHTML, /12 条/);
  assert.match(elements.get('r-occ-card').innerHTML, /20 条/);
  assert.match(elements.get('r-occ-card').innerHTML, /M5 80%/);
  assert.match(elements.get('r-occ-card').innerHTML, /Godot 快 5\.0x/);
  assert.match(elements.get('r-occ-card').innerHTML, /M5 快 6\.3x/);
  assert.match(elements.get('r-occ-card').innerHTML, /不含录屏/);
  assert.match(elements.get('r-godot-section').innerHTML, /Godot 调度器.*空闲/);
  S.routerHistoryMode = true;
  patchRouter();
  assert.match(elements.get('r-history-card').innerHTML, /openComputeCenter/);
  assert.match(elements.get('r-history-card').innerHTML, /routerLive/);
  assert.match(elements.get('r-history-card').innerHTML, /返回实时/);
  // Stale-day godotToday must NOT render under today's heading, and null/0 renders clean fallback.
  S.parts.router.router.godotToday = {day: '2020-01-01', runs: 99, passed: 99, failed: 0, m5Runs: 99, localRuns: 0, occupiedSeconds: 999, avgExecSeconds: 10, medianExecSeconds: 10, avgWaitSeconds: 0};
  patchRouter();
  assert.doesNotMatch(elements.get('r-occ-card').innerHTML, /99 条/);
  assert.match(elements.get('r-occ-card').innerHTML, /0 条/);
  assert.match(elements.get('r-occ-card').innerHTML, /今日暂无记录/);
  S.parts.router.router.godotToday = null;
  patchRouter();
  assert.match(elements.get('r-occ-card').innerHTML, /0 条/);
  S.parts.router.router.stale = true;
  patchRouter();
  assert.match(elements.get('r-banner').innerHTML, /只读/);
});

test('router slots, live table and details follow the same lease and never time a blocked or idle slot', () => {
  const {S,patchRouter,elements,document} = panelHarness('r-slots-grid','r-active-section','r-queue-card');
  S.mountedView = 'router';
  const active = [
    {id:'old',slotId:'v1',phase:'blocked_needs_operator',startedAt:1,displayName:'Old run'},
    {id:'new',slotId:'v1',phase:'verifying',startedAt:10,displayName:'New run'},
    {id:'other',slotId:'v1',phase:'blocked_needs_operator',startedAt:2,displayName:'Later stale'},
    {id:'gone',slotId:'v2',phase:'blocked_needs_operator',startedAt:3,displayName:'Old idle task'},
  ];
  const lease = {submissionId:'new',activeIndex:1,occupiedSince:1700000000,queueSeconds:122,occupiedSeconds:12};
  const slots = [
    {slotId:'v1',state:'leased',currentLease:lease},
    {slotId:'v2',state:'clean',currentLease:null,heartbeatAt:25,pkgAffinity:{taskId:'Stale affinity'}},
    {slotId:'v3',state:'offline',currentLease:null},
    {slotId:'v4',state:'recovering',currentLease:null},
  ];
  const queued = [{id:'next',displayName:'Next',queueSince:1699999900,startedAt:15,createdAt:16}];
  S.parts.router = {router:{available:true,verifyOverview:{slots,active,queued}}};
  patchRouter();
  const cards=elements.get('r-slots-grid').innerHTML;
  const running=elements.get('r-active-section').innerHTML;
  assert.match(cards,/空闲/);
  assert.match(cards,/离线/);
  assert.match(cards,/恢复中/);
  assert.equal((cards.match(/data-rts=/g)||[]).length,1);
  assert.match(cards,/data-rts="1700000000000" data-rkind="slotrun"/);
  assert.match(running,/data-rts="1700000000000" data-rkind="run"/);
  assert.match(running,/2m 02s/);
  for (const html of [cards,running]) {
    assert.match(html,/New run/);
    assert.doesNotMatch(html,/Old run|Later stale|Old idle task|Stale affinity/);
  }
  assert.equal(S._lastRouterRecords[0].occupiedSeconds,12);
  assert.equal(S._lastRouterRecords[0].queueSeconds,122);
  assert.equal(S._lastRouterRecords[1].id,'next');
  assert.match(elements.get('r-queue-card').innerHTML,/data-rts="1699999900000" data-rkind="wait"/);
  // An unavailable source must not make cached jobs look like they kept running.
  const clock = {dataset:{rts:'1700000000000',rkind:'slotrun'}};
  document.querySelectorAll = query => query === '[data-rts]' ? [clock] : [];
  Object.assign(S.parts.router.router,{stale:true,observedAt:'2023-11-14T22:13:32Z'});
  patchRouter();
  assert.equal(clock.textContent,'占槽 12s');
  slots[0]={slotId:'v1',state:'clean',currentLease:null};
  patchRouter();
  assert.equal(elements.get('r-active-section').innerHTML,'');
  assert.doesNotMatch(elements.get('r-slots-grid').innerHTML,/data-rts=|New run/);
  assert.equal(S._lastRouterRecords[0].id,'next');
});

test('router v6 panel surfaces M5/9950 hosts, checkin badges, compute admission, and separated blocked count', () => {
  const {S, patchRouter, elements} = panelHarness('r-banner', 'r-slots-grid', 'r-active-section', 'r-history-card');
  S.mountedView = 'router';
  const active = [
    ...Array.from({length: 40}, (_, i) => ({id:`blk-${i}`, slotId:'POB_Headless_03', phase:'blocked_needs_operator', displayName:`old-blocked-${i}`})),
    {id:'live-m5', slotId:'POB_M5_Verify_03', phase:'staging_candidate', displayName:'land:pob-m5-live'},
  ];
  const slots = [
    {slotId:'POB_M5_Verify_03', displayLabel:'POB 无头', hostId:'zgs-dev-macos-01', hostLabel:'M5', canCheckin:true, revisionLabel:'cs21188', state:'leased', currentLease:{submissionId:'live-m5', activeIndex:40, occupiedSince:1700000000, queueSeconds:25}},
    {slotId:'ZE_M5_Verify_01', hostId:'zgs-dev-macos-01', capabilities:['compile','headless'], loadedRev:'73e83d5ae0d10fced122db573b4fd65734a681b1', state:'clean', currentLease:null},
    {slotId:'POB_Headless', displayLabel:'POB 无头', hostId:'local', capabilities:['checkin','headless'], loadedChangeset:21187, state:'clean', currentLease:null},
  ];
  const computeAdmission = {
    source:'v6-direct', engine:'v6-rust', mode:'managed', fresh:true, targetSeq:1441, revision:'f962c1661470edae',
    nodes:[
      {hostId:'local', hostLabel:'9950', limit:0, capacity:4, reasonCode:'memory_limited', reasonZh:'内存受限', reasonEn:'mem limited'},
      {hostId:'zgs-dev-macos-01', hostLabel:'M5', limit:3, capacity:3, reasonCode:'dispatchable', reasonZh:'可派单', reasonEn:'ready'},
    ],
  };
  S.parts.router = {
    router: {
      available:true, runningCount:1, verifyBlockedCount:40, computeAdmission,
      verifyOverview:{slots, active, queued:[], blockedSummary:{count:40}, computeAdmission},
    },
    historyItems: [
      {id:'h1', slotId:'POB_M5_Verify_03', slotLabel:'POB 无头', task:'POB 无头 · land:pob-mp-p1', verifyOnly:false, landedChangeset:21189, outcome:'completed', occupiedSeconds:54.7},
      {id:'h2', slotId:'ZE_M5_Verify_01', slotLabel:'POB 无头', displayName:'verify:ze-unit', verifyOnly:true, outcome:'completed', occupiedSeconds:30.0},
    ],
  };
  patchRouter();
  const banner = elements.get('r-banner').innerHTML;
  const grid = elements.get('r-slots-grid').innerHTML;
  const running = elements.get('r-active-section').innerHTML;
  assert.match(banner, /v6-rust · #1441 · f962c16/);
  assert.match(banner, /9950 0\/4 内存受限/);
  assert.match(banner, /M5 3\/3 可派单/);
  assert.match(banner, /历史阻塞 40/);
  assert.match(grid, /POB_M5_Verify_03/);
  assert.match(grid, /ZE_M5_Verify_01/);
  assert.match(grid, /POB_Headless/);
  assert.match(grid, /签入/);
  assert.match(grid, /仅验/);
  assert.match(grid, /cs21188/);
  assert.match(grid, /73e83d5/);
  assert.doesNotMatch(grid, /POB 无头|old-blocked-0/);
  assert.match(running, /M5/);
  assert.match(running, /POB_M5_Verify_03/);
  assert.match(running, /land:pob-m5-live/);
  assert.doesNotMatch(running, /old-blocked-0/);
});

test('router multi-project chips merge v6 repo prefixes, filter slots/jobs by repoBranchKey prefix, and infer P5 hosts', () => {
  const {S, patchRouter, elements} = panelHarness(
    'r-projects', 'r-slots-title', 'r-slots-sub', 'r-slots-grid',
    'r-active-section', 'r-queue-card', 'r-history-card', 'r-occ-card',
  );
  S.mountedView = 'router';
  const p5Branch = 'ZGSProject_5:/main/pipeline06-visual-polish-r8-20260912';
  const active = [
    {id: 'run-pob', slotId: 'POB_M5_Verify_01', repoBranchKey: 'POB:/main', phase: 'verifying', displayName: 'verify:pob-main'},
    {id: 'run-p5', slotId: 'P5_M5_Verify_01', repoBranchKey: p5Branch, phase: 'staging_candidate', displayName: 'land:p5-polish'},
  ];
  const slots = [
    {slotId: 'POB_M5_Verify_01', hostId: 'zgs-dev-macos-01', repoBranchKey: 'POB:/main', state: 'leased', currentLease: {submissionId: 'run-pob', activeIndex: 0, occupiedSince: 1700000000}},
    {slotId: 'POB_Tools_01', hostId: 'local', repoBranchKey: 'POB_Tools:/main', state: 'clean', currentLease: null},
    {slotId: 'P5_Headless_01', repoBranchKey: p5Branch, state: 'clean', currentLease: null},
    {slotId: 'P5_M5_Verify_01', repoBranchKey: p5Branch, state: 'leased', currentLease: {submissionId: 'run-p5', activeIndex: 1, occupiedSince: 1700000010}},
    {slotId: 'ZE_Host_01', hostId: 'local', repoBranchKey: 'zeroengine:/main', state: 'clean', currentLease: null},
  ];
  const queued = [
    {id: 'q-pob', repoBranchKey: 'POB:/main', displayName: 'queue:pob-job', queueSince: 1699999900},
    {id: 'q-p5', repoBranchKey: p5Branch, displayName: 'queue:p5-job', queueSince: 1699999910},
    {id: 'q-ze', repoBranchKey: 'zeroengine:/main', displayName: 'queue:ze-job', queueSince: 1699999920},
  ];
  // Hybrid 18761 + 18762: Direct Core has POB + ZGSProject_5, while zeroengine & POB_Tools exist only on v6.
  S.parts.router = {
    router: {
      available: true,
      projects: [
        {key: 'dc-pob-key', name: 'POB'},
        {key: 'dc-p5-key', name: 'ZGSProject_5'},
      ],
      verifyOverview: {slots, active, queued},
    },
    historyItems: [
      {id: 'h-p5-local', slotId: 'P5_Headless_01', repoBranchKey: p5Branch, displayName: 'verify:p5-local', outcome: 'completed', occupiedSeconds: 42},
      {id: 'h-p5-m5', slotId: 'P5_M5_Verify_01', repoBranchKey: p5Branch, displayName: 'land:p5-m5', outcome: 'completed', occupiedSeconds: 51},
    ],
  };

  patchRouter();
  const chipsHtml = elements.get('r-projects').innerHTML;
  assert.match(chipsHtml, /data-rproj="dc-pob-key">POB<\/button>/);
  assert.match(chipsHtml, /data-rproj="dc-p5-key">ZGSProject_5<\/button>/);
  assert.match(chipsHtml, /data-rproj="zeroengine">zeroengine<\/button>/);
  assert.match(chipsHtml, /data-rproj="POB_Tools">POB_Tools<\/button>/);
  // Deduplicated: no duplicate POB or ZGSProject_5 buttons.
  assert.equal((chipsHtml.match(/>POB<\/button>/g) || []).length, 1);
  assert.equal((chipsHtml.match(/>ZGSProject_5<\/button>/g) || []).length, 1);

  // P5 slot host inference without hostId: P5_Headless_01 -> 9950, P5_M5_Verify_01 -> M5!
  const allGrid = elements.get('r-slots-grid').innerHTML;
  assert.match(allGrid, /<span class="badge">9950<\/span><b class="trunc">P5_Headless_01<\/b>/);
  assert.match(allGrid, /<span class="badge">M5<\/span><b class="trunc">P5_M5_Verify_01<\/b>/);

  // Select Direct Core ZGSProject_5 chip -> filters slots, active, and queued via `<project>:` prefix!
  S.routerProject = 'dc-p5-key';
  patchRouter();
  assert.equal(elements.get('r-slots-title').textContent, '验证槽位池 (2/5)');
  const p5Grid = elements.get('r-slots-grid').innerHTML;
  const p5Active = elements.get('r-active-section').innerHTML;
  const p5Queue = elements.get('r-queue-card').innerHTML;
  assert.match(p5Grid, /P5_Headless_01/);
  assert.match(p5Grid, /P5_M5_Verify_01/);
  assert.doesNotMatch(p5Grid, /POB_M5_Verify_01|ZE_Host_01|POB_Tools_01/);
  assert.match(p5Active, /land:p5-polish/);
  assert.doesNotMatch(p5Active, /verify:pob-main/);
  assert.match(p5Queue, /queue:p5-job/);
  assert.doesNotMatch(p5Queue, /queue:pob-job|queue:ze-job/);

  // Prefix isolation: POB must NOT match POB_Tools:/main!
  S.routerProject = 'dc-pob-key';
  patchRouter();
  assert.equal(elements.get('r-slots-title').textContent, '验证槽位池 (1/5)');
  assert.match(elements.get('r-slots-grid').innerHTML, /POB_M5_Verify_01/);
  assert.doesNotMatch(elements.get('r-slots-grid').innerHTML, /POB_Tools_01|P5_Headless_01/);

  // Pure v6 mode (18761 phased out -> r.projects is empty): chips derive directly from slots!
  S.parts.router.router.projects = [];
  S.routerProject = 'ZGSProject_5';
  patchRouter();
  const pureV6Chips = elements.get('r-projects').innerHTML;
  assert.match(pureV6Chips, /data-rproj="POB">POB<\/button>/);
  assert.match(pureV6Chips, /data-rproj="ZGSProject_5">ZGSProject_5<\/button>/);
  assert.match(pureV6Chips, /data-rproj="zeroengine">zeroengine<\/button>/);
  assert.match(elements.get('r-slots-grid').innerHTML, /P5_Headless_01/);
  assert.doesNotMatch(elements.get('r-slots-grid').innerHTML, /POB_M5_Verify_01|ZE_Host_01/);
});

test('thirty day weekly and daily activity cover the same dates', () => {
  const {S, patchUsageLedger, elements} = panelHarness('u-activity-viz');
  S.mountedView='usage';
  S.period='30d';
  S.parts.ledger={heatmap84d:Array.from({length:84},(_,i)=>({date:String(i), total:100}))};
  for (const grain of ['weekly','daily']) {
    S.grain=grain;
    patchUsageLedger();
    const html=elements.get('u-activity-viz').innerHTML;
    const values=Array.from(html.matchAll(/data-hval="(\d+)"/g), m=>Number(m[1]));
    assert.equal(values.reduce((a,b)=>a+b,0),3000);
  }
});

test('quota panel renders per-account local-day today tokens and calibrated 100% token and USD estimates', () => {
  const { S, patchQuota, elements } = panelHarness('q-grid', 'q-scroll', 'q-advice', 'q-count');
  S.mountedView = 'quota';
  const todayLocal = '2026-12-27';
  S.parts.quota = {
    todayLocalDate: todayLocal,
    providerUsdPerToken: { codex: 0.0000099 }, // must NOT be multiplied into Codex calibrated estimates!
    cardMeta: { 'codex.a': { dockStatus: 'visible' }, 'codex.b': { dockStatus: 'visible' } },
    quota: {
      cards: [
        {
          key: 'codex.a', provider: 'codex', label: 'Codex · 1', badge: 'pro', accent: '#45bfa3',
          accountTodayTokens: 831_150_000, accountTodayDate: todayLocal, accountTodaySource: 'local-jsonl',
          windows: [{
            label: '7d', usedPercent: 18, durationSeconds: 604800,
            tokenEstimate: {
              observedTokens: 855_000_000, observedSpanPercent: 15, coversCycleStart: true,
              currentCapacityTokens: 5_700_000_000, currentCapacityUsd: 11_000,
              averageCapacityTokens: 43_470_000_000,
              medianCapacityTokens: 3_840_000_000, medianCapacityUsd: 7_596,
              completedCycles: 7, calibratedCycles: 3,
              capacityTokensMin: 5_340_000_000, capacityTokensMax: 6_110_000_000,
              preliminary: false, source: 'jsonl-closed-bucket',
            },
          }],
        },
        {
          key: 'codex.b', provider: 'codex', label: 'Codex · 2', badge: 'pro', accent: '#45bfa3',
          accountTodayTokens: 1_708_840_000, accountTodayDate: todayLocal, accountTodaySource: 'local-jsonl',
          windows: [{
            label: '7d', usedPercent: 3, durationSeconds: 604800,
            tokenEstimate: {
              observedTokens: 120_000_000, observedSpanPercent: 2, coversCycleStart: true,
              currentCapacityTokens: null, currentCapacityUsd: null,
              averageCapacityTokens: 43_470_000_000,
              medianCapacityTokens: 3_640_000_000, medianCapacityUsd: 6_879,
              completedCycles: 10, calibratedCycles: 2,
              preliminary: false, source: 'jsonl-closed-bucket',
            },
          }],
        },
      ],
    },
  };
  patchQuota();
  const html = elements.get('q-grid').innerHTML;
  assert.match(html, /本账号今日 831\.15M tok/);
  assert.match(html, /本账号今日 1\.71B tok/);
  assert.match(html, /满额估算 ≈5\.70B · ≈\$11\.0K \(5\.34B–6\.11B\)/);
  assert.match(html, /历史中位 ≈3\.64B · ≈\$6,879 \(2轮\)/);
  assert.doesNotMatch(html, /43\.47B/);

  // Multi-device partial reading WITH clean historical median keeps the clean median + multi-device tag.
  S.parts.quota.quota.cards[0].windows[0].tokenEstimate.multiDevicePartial = true;
  S.parts.quota.quota.cards[0].windows[0].tokenEstimate.localCoveragePercent = 45;
  patchQuota();
  const multiMedHtml = elements.get('q-grid').innerHTML;
  assert.match(multiMedHtml, /含多端·本机约45%/);
  assert.match(multiMedHtml, /历史中位 ≈3\.84B · ≈\$7,596 \(3轮\)/);
  assert.doesNotMatch(multiMedHtml, /本机估 ≈5\.70B/);
  assert.doesNotMatch(multiMedHtml, /波动待稳/);

  // Without clean historical median, multi-device renders amber partial local estimate,
  // and `localCoveragePercent == null` keeps `含多端·不入历史` without dropping the notice.
  S.parts.quota.quota.cards[0].windows[0].tokenEstimate.medianCapacityTokens = null;
  S.parts.quota.quota.cards[0].windows[0].tokenEstimate.medianCapacityUsd = null;
  patchQuota();
  const multiNoMedHtml = elements.get('q-grid').innerHTML;
  assert.match(multiNoMedHtml, /含多端·本机约45%/);
  assert.match(multiNoMedHtml, /本机估 ≈5\.70B/);

  S.parts.quota.quota.cards[0].windows[0].tokenEstimate.localCoveragePercent = null;
  patchQuota();
  const multiNullCovHtml = elements.get('q-grid').innerHTML;
  assert.match(multiNullCovHtml, /含多端·不入历史/);
  assert.doesNotMatch(multiNullCovHtml, /0%/);

  // Calibrated cross-model USD average + per-model pure-bucket Token averages render cleanly.
  S.parts.quota.quota.cards[0].windows[0].tokenEstimate.multiDevicePartial = false;
  S.parts.quota.quota.cards[0].windows[0].tokenEstimate.calibratedAverageUsd = 9_680;
  S.parts.quota.quota.cards[0].windows[0].tokenEstimate.modelEstimates = [
    { model: 'gpt-6.3-astra', averageCapacityTokens: 4_850_000_000, calibratedCycles: 3 },
  ];
  S.parts.quota.quota.cards[0].windows[0].tokenEstimate.planBaseline = {
    plan: 'pro', cycles: 9, accounts: 4, averageCapacityUsd: 9_690, medianCapacityUsd: 9_684,
    models: [
      { model: 'gpt-6.3-astra', cycles: 9, accounts: 4, averageCapacityTokens: 4_860_000_000 },
      { model: 'gpt-5.4-mini', cycles: 2, accounts: 1, averageCapacityTokens: 12_000_000_000 },
    ],
  };
  patchQuota();
  const avgHtml = elements.get('q-grid').innerHTML;
  assert.match(avgHtml, /Pro 同档均值 \(9轮\/4号\) · USD ≈\$9,690 \(中位 ≈\$9,684\)/);
  assert.match(avgHtml, /分模型: Astra ≈4\.86B \(9轮\) · GPT-5\.4-mini ≈12\.00B \(2轮\)/);
  assert.match(avgHtml, /本号均值 \(3轮\) · USD ≈\$9,680/);
});

test('quota panel scopes weekly_blocked reset time per model group and displays AGY depletion pace', () => {
  const { S, patchQuota, elements } = panelHarness('q-grid', 'q-scroll', 'q-advice', 'q-count');
  S.mountedView = 'quota';
  S.parts.settings = { settings: { antigravityPrimaryGroup: 'Gemini Models' } };
  const farFuture = new Date(Date.now() + 72 * 3600_000).toISOString();
  const nearFuture = new Date(Date.now() + 24 * 3600_000).toISOString();
  S.parts.quota = {
    todayLocalDate: '2026-12-27',
    cardMeta: { 'cockpit:antigravity:u1': { dockStatus: 'visible' } },
    quota: {
      cards: [{
        key: 'cockpit:antigravity:u1',
        provider: 'antigravity',
        label: 'u***@gmail.com',
        badge: 'Google AI Ultra',
        accent: '#739df5',
        windows: [
          {
            label: 'Gemini · 7d', usedPercent: 100, durationSeconds: 604800, resetsAt: nearFuture,
            pace: { status: 'exhausted', labelZh: '已耗尽 · 等待重置', labelEn: 'Depleted · Waiting for reset' },
          },
          {
            label: 'Gemini · 5h', usedPercent: 15, durationSeconds: 18000, resetsAt: nearFuture,
            pace: { status: 'weekly_blocked', labelZh: '周限额已耗尽 · 短窗受阻', labelEn: 'Weekly limit full · 5h blocked' },
          },
          {
            label: 'Claude/GPT · 7d', usedPercent: 100, durationSeconds: 604800, resetsAt: farFuture,
            pace: { status: 'warning', hoursToEmpty: 43.6, labelZh: '按当前节奏约 43.6h 耗尽', labelEn: '~43.6h to empty' },
          },
        ],
      }],
    },
  };
  patchQuota();
  const html = elements.get('q-grid').innerHTML;
  assert.match(html, /按当前节奏约 43\.6h 耗尽/);
  // Gemini · 5h weekly_blocked must show Gemini · 7d's ~24h reset, NOT Claude/GPT · 7d's ~72h reset!
  assert.match(html, /解除周限 (23h|24h|1d)/);
  assert.doesNotMatch(html, /解除周限 3d/);

  // Once Gemini · 7d passes its reset timestamp, stale exhausted & weekly_blocked warnings must clear cleanly.
  const pastReset = new Date(Date.now() - 5 * 60_000).toISOString();
  S.parts.quota.quota.cards[0].windows[0].resetsAt = pastReset;
  patchQuota();
  const postHtml = elements.get('q-grid').innerHTML;
  assert.match(postHtml, /重置时间已到 · 待刷新/);
  assert.doesNotMatch(postHtml, /已耗尽 · 等待重置/);
  assert.doesNotMatch(postHtml, /周限额已耗尽 · 短窗受阻/);
  assert.doesNotMatch(postHtml, /解除周限 —/);
});

test('usage activity hover shows formatted daily total and per-provider breakdown and survives re-hover', () => {
  const listeners = new Map();
  const makeEl = () => ({
    dataset: {}, style: {}, innerHTML: '', textContent: '',
    classList: {
      set: new Set(),
      add(c) { this.set.add(c); },
      remove(c) { this.set.delete(c); },
      toggle(c, on) { if (on) this.set.add(c); else this.set.delete(c); },
      contains(c) { return this.set.has(c); },
    },
  });
  const elements = new Map(['u-activity-viz', 'u-heat-tip'].map(id => [id, makeEl()]));
  let timers = [];
  const page = {
    document: {
      addEventListener(ev, fn) { listeners.set(ev, fn); },
      querySelectorAll: () => [],
      getElementById: id => elements.get(id),
    },
    window: {},
    setInterval() {},
    setTimeout(fn) { timers.push(fn); return timers.length; },
    clearTimeout() {},
  };
  const source = readFileSync('crates/zgs-app/src/ui/app.js', 'utf8');
  vm.runInNewContext(source.replace("post('ready');", 'window.panel = { S, patchUsageLedger };'), page);
  const { S, patchUsageLedger } = page.window.panel;
  S.mountedView = 'usage';
  S.period = 'all';
  S.parts.ledger = {
    heatmap84d: Array.from({ length: 84 }, (_, i) => ({
      date: `2026-12-${String((i % 28) + 1).padStart(2, '0')}`,
      total: i === 83 ? 4_810_000_000 : 100_000_000,
      byProvider: i === 83 ? { codex: 3_120_000_000, agy: 1_690_000_000 } : { codex: 100_000_000 },
    })),
  };
  patchUsageLedger();
  const vizHtml = elements.get('u-activity-viz').innerHTML;
  assert.match(vizHtml, /data-htotal="4810000000"/);
  assert.match(vizHtml, /data-hbreak="codex:3120000000,agy:1690000000"/);

  const cell = {
    dataset: { hdate: '2026-12-28', hval: '4810000000', htotal: '4810000000', hbreak: 'codex:3120000000,agy:1690000000' },
    closest: () => cell,
    contains: () => false,
  };
  const tip = elements.get('u-heat-tip');
  listeners.get('mouseover')({ target: cell });
  assert.ok(tip.classList.contains('active'));
  assert.match(tip.innerHTML, /2026-12-28/);
  assert.match(tip.innerHTML, /总计.*4\.81B/);
  assert.match(tip.innerHTML, /Codex 3\.12B/);
  assert.match(tip.innerHTML, /AGY 1\.69B/);

  // Mouseout restores default tip, and hovering the same cell again re-applies hover HTML!
  listeners.get('mouseout')({ target: cell, relatedTarget: null });
  timers.forEach(fn => fn());
  assert.ok(!tip.classList.contains('active'));
  assert.doesNotMatch(tip.innerHTML, /Codex 3\.12B/);
  listeners.get('mouseover')({ target: cell });
  assert.match(tip.innerHTML, /总计.*4\.81B/);

  // Scoped provider shows both provider tokens and full daily total.
  S.selectedProvider = 'codex';
  const scopedCell = { ...cell, dataset: { ...cell.dataset, hval: '3120000000' }, closest: () => scopedCell };
  listeners.get('mouseover')({ target: scopedCell });
  assert.match(tip.innerHTML, /Codex.*3\.12B/);
  assert.match(tip.innerHTML, /总计 4\.81B/);

  // Live ledger DOM replacement while hovered resets sticky hover state cleanly.
  S.selectedProvider = '';
  S.parts.ledger.heatmap84d[83].total = 5_100_000_000;
  patchUsageLedger();
  assert.ok(!tip.dataset.hovering);
  assert.ok(!tip.classList.contains('active'));
  assert.match(tip.innerHTML, /12周日均/);
});

test('quota panel renders official reset forecast banner when enabled and hides when disabled', () => {
  const { S, patchQuota, elements } = panelHarness('q-grid', 'q-scroll', 'q-reset-forecast-banner', 'q-strategy-banner');
  S.mountedView = 'quota';
  S.parts.settings = { settings: {} };
  S.parts.quota = {
    todayLocalDate: '2026-12-29',
    cardMeta: {},
    quota: { cards: [] },
    resetForecast: { enabled: false, sourceKind: 'disabled', providers: {} },
  };
  patchQuota();
  assert.equal(elements.get('q-reset-forecast-banner').innerHTML, '');

  const futureIso = new Date(Date.now() + 10 * 3600_000).toISOString();
  const recentIso = new Date(Date.now() - 2 * 3600_000).toISOString();
  S.parts.quota.resetForecast = {
    enabled: true,
    mode: 'auto',
    sourceKind: 'custom',
    stale: false,
    generatedAt: recentIso,
    providers: {
      codex: {
        provider: 'codex',
        product: 'Codex',
        status: 'imminent',
        activeForecast: {
          eventId: '2137714741552595054',
          signal: 'imminent',
          announcedAt: recentIso,
          expectedAt: futureIso,
          expectedTimeExact: false,
          summaryZh: '官方称明天将再次重置额度。',
          url: 'https://x.com/thsottiaux/status/2137714741552595054',
        },
        recentEvents: [],
      },
      antigravity: {
        provider: 'antigravity',
        product: 'AGY',
        status: 'rolling_out',
        latestReset: {
          eventId: '2137657618319728735',
          signal: 'rolling_out',
          announcedAt: recentIso,
          summaryZh: 'AGY 宣布重置 Gemini 额度。',
          url: 'https://x.com/_mohansolo/status/2137657618319728735',
          modelScope: ['Gemini'],
        },
        recentEvents: [],
      },
    },
  };
  patchQuota();
  const bannerHtml = elements.get('q-reset-forecast-banner').innerHTML;
  assert.match(bannerHtml, /官方额度重置预告/);
  assert.match(bannerHtml, /自建监控源/);
  assert.match(bannerHtml, /北京时间|本地时间\(UTC/);
  assert.match(bannerHtml, /大致预计/);
  assert.match(bannerHtml, /原帖未定具体钟点/);
  assert.match(bannerHtml, /官方称明天将再次重置额度/);
  assert.match(bannerHtml, /AGY 宣布重置 Gemini 额度/);
  assert.match(bannerHtml, /data-notice-url="https:\/\/x\.com\/thsottiaux\/status\/2137714741552595054"/);

  // Explicit clock-hour forecast renders exact timestamp + original TZ hint instead of fuzzy phrasing
  S.parts.quota.resetForecast.providers.codex.activeForecast.expectedTimeExact = true;
  S.parts.quota.resetForecast.providers.codex.activeForecast.deadline = true;
  S.parts.quota.resetForecast.providers.codex.activeForecast.etaText = 'by 4pm PST';
  patchQuota();
  const exactHtml = elements.get('q-reset-forecast-banner').innerHTML;
  assert.match(exactHtml, /最晚/);
  assert.match(exactHtml, /原帖 by 4pm PST/);
  assert.doesNotMatch(exactHtml, /原帖未定具体钟点/);
});

test('router panel renders local Godot scheduler active/queued rows, escapes HTML, and hides in history mode', () => {
  const {S, patchRouter, elements, document} = panelHarness('r-godot-section', 'r-active-section', 'r-queue-card');
  S.mountedView = 'router';
  S.parts.router = {
    router: {
      available: true,
      observedAt: '2023-11-14T22:13:50Z',
      stale: true,
      runningCount: 2,
      queuedCount: 2,
      godotAdmission: {
        available: true,
        scope: 'v1',
        activeCount: 2,
        activeGpuCount: 1,
        activeExclusiveCount: 1,
        activeCpuCount: 1,
        queuedCount: 2,
        queuedGpuCount: 2,
        queuedExclusiveCount: 0,
        legacyWaiterCount: 1,
        active: [
          {leaseId:'a1', pid:4100, gpu:true, exclusive:true, mode:'play', project:'<img src=x onerror=1>', fairLevel:2, sinceUnix:1700000000},
          {leaseId:'a2', pid:4101, gpu:false, exclusive:false, mode:'test', host:'M5', project:'zeroengine-godot', fairLevel:2, sinceUnix:1700000010},
        ],
        queued: [
          {leaseId:'q1', pid:4200, gpu:true, exclusive:false, mode:'play', seq:199, fairLevel:0, sinceUnix:1699999900},
          {leaseId:'q2', pid:4201, gpu:true, exclusive:false, mode:'record', project:'zgs-project-5', seq:235, fairLevel:2, sinceUnix:1699999990},
        ],
      },
    },
  };
  const runClock = {dataset:{rts:'1700000000000', rkind:'run'}, classList:{toggle(){}}};
  const waitClock = {dataset:{rts:'1699999900000', rkind:'wait'}, classList:{toggle(){}}};
  document.querySelectorAll = q => q === '[data-rts]' ? [runClock, waitClock] : [];
  patchRouter();
  const html = elements.get('r-godot-section').innerHTML;
  assert.match(html, /Godot 调度器 \(2 \/ 2\)/);
  assert.match(html, /旧副本 1/);
  assert.match(html, /GPU 独占/);
  assert.match(html, /9950/);
  assert.match(html, />M5</);
  assert.match(html, /&lt;img src=x onerror=1&gt;/);
  assert.doesNotMatch(html, /<img src=x/);
  assert.doesNotMatch(html, /play\s*·\s*play/);
  assert.match(html, /#199/);
  assert.match(html, /旧版副本/);
  assert.match(html, /fair v2/);
  assert.match(html, /data-rts="1700000000000" data-rkind="run"/);
  assert.match(html, /data-rts="1699999900000" data-rkind="wait"/);
  assert.equal(runClock.textContent, '30s');
  assert.equal(waitClock.textContent, '2m 10s');
  assert.equal(elements.get('r-queue-card').innerHTML, '');

  // Zero active/queued keeps a persistent idle Godot card (aligned with Unity idle slots).
  S.parts.router.router.godotAdmission = {available:false, scope:'v1', activeCount:0, queuedCount:0, active:[], queued:[]};
  patchRouter();
  const idleHtml = elements.get('r-godot-section').innerHTML;
  assert.match(idleHtml, /Godot 调度器 \(0 \/ 0\)/);
  assert.match(idleHtml, /空闲/);
  assert.match(idleHtml, /当前空闲/);
  assert.match(elements.get('r-queue-card').innerHTML, /当前无等待排队任务/);

  // Absent/disabled godotAdmission hides Godot card cleanly.
  S.parts.router.router.godotAdmission = null;
  patchRouter();
  assert.equal(elements.get('r-godot-section').innerHTML, '');

  // History mode also hides Godot card.
  S.parts.router.router.godotAdmission = {available:true, scope:'v1', activeCount:1, queuedCount:0, active:[{pid:1, gpu:false, mode:'test'}], queued:[]};
  S.routerHistoryMode = true;
  patchRouter();
  assert.equal(elements.get('r-godot-section').innerHTML, '');
});

test('router today summary card shows apples-to-apples speed ratio and skips record-only or duplicate Unity-faster badges', () => {
  const {S, patchRouter, elements} = panelHarness('r-occ-card');
  S.mountedView = 'router';
  const today = new Date();
  const todayStr = `${today.getFullYear()}-${String(today.getMonth() + 1).padStart(2, '0')}-${String(today.getDate()).padStart(2, '0')}`;
  S.parts.router = {
    todayLocalDate: todayStr,
    router: {
      available: true,
      historyDays: [{date: todayStr, total: 10, dispatchedCount: 10, measuredCount: 10, occupiedSeconds: 1200}],
      godotToday: {
        day: todayStr, runs: 12, passed: 12, failed: 0, m5Runs: 10, localRuns: 2,
        occupiedSeconds: 600, avgExecSeconds: 50, medianExecSeconds: 45, avgWaitSeconds: 0.2,
        verifyRuns: 10, verifyMedianExecSeconds: 40, m5VerifyRuns: 8, m5VerifyMedianSeconds: 30, recordRuns: 2,
      },
    },
  };
  patchRouter();
  const html = elements.get('r-occ-card').innerHTML;
  assert.match(html, /badge gen">Godot 快 3\.0x</);
  assert.match(html, /badge gen">M5 快 4\.0x</);
  assert.match(html, /不含录屏/);

  // Record-only day must NOT emit apples-to-oranges speed ratio against record duration.
  S.parts.router.router.godotToday = {
    day: todayStr, runs: 4, passed: 4, failed: 0, m5Runs: 4, localRuns: 0,
    occupiedSeconds: 480, avgExecSeconds: 120, medianExecSeconds: 120, avgWaitSeconds: 0.1,
    verifyRuns: 0, verifyMedianExecSeconds: null, m5VerifyRuns: 0, m5VerifyMedianSeconds: null, recordRuns: 4,
  };
  patchRouter();
  const recHtml = elements.get('r-occ-card').innerHTML;
  assert.doesNotMatch(recHtml, /快 \d|持平|faster|Parity/);

  // Both Godot overall and M5 slower than Unity -> only single neutral Unity-faster badge, no duplicate.
  S.parts.router.router.godotToday = {
    day: todayStr, runs: 6, passed: 6, failed: 0, m5Runs: 4, localRuns: 2,
    occupiedSeconds: 1080, avgExecSeconds: 180, medianExecSeconds: 180, avgWaitSeconds: 0.1,
    verifyRuns: 6, verifyMedianExecSeconds: 180, m5VerifyRuns: 4, m5VerifyMedianSeconds: 160, recordRuns: 0,
  };
  patchRouter();
  const slowHtml = elements.get('r-occ-card').innerHTML;
  assert.match(slowHtml, /<span class="badge">Unity 快 1\.5x<\/span>/);
  assert.equal((slowHtml.match(/Unity 快/g) || []).length, 1);
});
