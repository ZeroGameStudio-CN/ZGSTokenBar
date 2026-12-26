import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import vm from 'node:vm';

test('usage chart, legend, and keyed session rows share display precision and provider scope', () => {
  const elements = new Map(['u-hero-num', 'u-rate-title', 'u-rate-legend', 'u-rate-rail'].map(id => [id, { dataset: {} }]));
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
  const p = { providerId: 'codex', displayName: 'Codex', windowTokS: 2.55, sharePercent: 25, sparkline60s: [0, 2.6] };
  const turn = { ...p, sessionId: 's', turnId: 't', phase: 'completed', title: 'Original' };
  S.mountedView = 'usage';
  S.parts.live = { liveRate: { totalTokS: 10.2, providers: [p], sparkline60s: [0, 10.2] } };
  patchUsageLive();
  assert.equal(elements.get('u-hero-num').textContent, '10.2');
  S.selectedProvider = 'codex';
  patchUsageLive();
  assert.equal(elements.get('u-hero-num').textContent, '2.6');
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
  assert.equal(page.window.badges({ provider: 'codex' }).length, 0);
  assert.match(page.window.badges({ benefits: { creditsUnlimited: true } }).join(' '), /不限/);
});

function panelHarness(...ids) {
  const elements = new Map(ids.map(id => [id, {dataset: {}, style: {}, classList: { toggle() {} }}]));
  const page = {
    document: {addEventListener() {}, querySelectorAll: () => [], getElementById: id => elements.get(id)},
    window: {}, setInterval() {}, requestAnimationFrame(fn) {fn(); return 0;},
  };
  const source = readFileSync('crates/zgs-app/src/ui/app.js','utf8');
  vm.runInNewContext(source.replace("post('ready');", "window.panel = {S, patchRouter, patchUsageLedger};"), page);
  return { ...page.window.panel, elements };
}

test('router renders every queue row, matches slot IDs exactly and refreshes changed history rows', () => {
  const {S, patchRouter, elements} = panelHarness('r-history-card','r-queue-card','r-banner');
  S.mountedView = 'router';
  const queued = Array.from({length: 55}, (_, i) => ({slotId: i%2 ? 'v1':'v10', displayName: 'task-'+i}));
  S.parts.router = {router: {available:true, verifyOverview:{queued}}, historyItems:queued.map((q,i)=>({...q,id:i}))};
  patchRouter();
  const card = elements.get('r-queue-card');
  assert.match(card.innerHTML, /task-54/);
  S.routerSlot = 'v1';
  patchRouter();
  assert.equal((card.innerHTML.match(/data-rjson/g)||[]).length,27);
  S.routerSlot = '';
  S.routerHistoryMode = true;
  patchRouter();
  S.parts.router.historyItems[5].displayName = 'corrected-6';
  S.parts.router.historyItems[5].outcome = 'failed';
  patchRouter();
  const html = elements.get('r-history-card').innerHTML;
  assert.match(html, /corrected-6/);
  assert.match(html, /failed/);
  assert.equal(S._lastRouterRecords[5].displayName,'corrected-6');
  S.parts.router.router.stale = true;
  patchRouter();
  assert.match(elements.get('r-banner').innerHTML,/只读/);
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
