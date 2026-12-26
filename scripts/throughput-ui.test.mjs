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
