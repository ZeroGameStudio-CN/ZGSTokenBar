import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';

const [cli, fixture] = process.argv.slice(2);
if (!cli || !fixture) throw new Error('Expected published CLI path and fixture root.');
fs.mkdirSync(fixture, { recursive: true });
const data = path.join(fixture, 'isolated-data');
const env = { ...process.env, ZGSTOKENBAR_DATA_DIRECTORY: data };
for (const key of ['COCKPIT_TOOLS_DATA_DIR', 'CODEX_HOME', 'ANTIGRAVITY_DATA_DIR', 'CLAUDE_CONFIG_DIR', 'GROK_HOME', 'APPDATA', 'LOCALAPPDATA', 'USERPROFILE']) {
  env[key] = path.join(fixture, 'sandbox', key);
  fs.mkdirSync(env[key], { recursive: true });
}

function invoke(args, expectedStatus = 0) {
  const result = spawnSync(cli, [...args, '--json'], {
    encoding: 'utf8',
    env,
    windowsHide: true,
    timeout: 15000,
  });
  assert.ifError(result.error);
  assert.equal(result.status, expectedStatus, `args=${args.join(' ')}\nstdout=${result.stdout}\nstderr=${result.stderr}`);
  assert.equal(result.stderr, '');
  const envelope = JSON.parse(result.stdout);
  assert.equal(envelope.schemaVersion, 1);
  assert.equal(envelope.ok, expectedStatus === 0);
  return envelope;
}

const rootHelp = invoke(['help']);
assert.ok(rootHelp.result.commands.some(line => line.startsWith('config prefs')));

const routerHelp = invoke(['router', 'help']);
assert.ok(routerHelp.result.commands.some(line => line.includes('|godot|history|details|projects|project <key|all>')));

const configHelp = invoke(['config', 'help']);
assert.equal(configHelp.command, 'config help');
assert.ok(configHelp.result.commands.some(line => line.includes('--period')));

const initial = invoke(['--profile', 'headless', 'config', 'prefs']);
assert.equal(initial.result.usageBreakdownPeriod, 'week');
assert.equal(initial.result.usageActivityGrain, 'daily');
assert.equal(initial.result.usageSelectedProvider, '');
assert.equal(initial.result.usageBoardLightTheme, false);
assert.deepEqual(initial.result.usageBoardCollapsedLedgers, []);
assert.equal(initial.result.routerHistoryScope, 'today');
assert.equal(initial.result.refreshMinutes, 5);

const updated = invoke([
  '--profile', 'headless', 'config', 'prefs',
  '--period', 'today',
  '--grain', 'weekly',
  '--provider', 'codex',
  '--provider-order', 'grok,codex,agy',
  '--usage-board-theme', 'light',
  '--usage-board-collapsed-ledgers', 'codex,grok',
  '--router-scope', 'all',
  '--refresh-minutes', '17',
]);
assert.equal(updated.result.usageBreakdownPeriod, 'today');
assert.equal(updated.result.usageActivityGrain, 'weekly');
assert.equal(updated.result.usageSelectedProvider, 'codex');
assert.deepEqual(updated.result.usageProviderOrder, ['grok', 'codex', 'agy']);
assert.equal(updated.result.usageBoardLightTheme, true);
assert.deepEqual(updated.result.usageBoardCollapsedLedgers, ['codex', 'grok']);
assert.equal(updated.result.routerHistoryScope, 'all');
assert.equal(updated.result.refreshMinutes, 17);

const readBack = invoke(['--profile', 'headless', 'config', 'prefs']);
assert.deepEqual(readBack.result, updated.result);

const badPeriod = invoke(['--profile', 'headless', 'config', 'prefs', '--period', 'century'], 2);
assert.equal(badPeriod.error.code, 'invalid_arguments');
const badRefresh = invoke(['--profile', 'headless', 'config', 'prefs', '--refresh-minutes', '99'], 2);
assert.equal(badRefresh.error.code, 'invalid_arguments');
const badOrder = invoke(['--profile', 'headless', 'config', 'prefs', '--provider-order', 'codex,bogus'], 2);
assert.equal(badOrder.error.code, 'invalid_arguments');
const badCollapsed = invoke(['--profile', 'headless', 'config', 'prefs', '--usage-board-collapsed-ledgers', 'bogus'], 2);
assert.equal(badCollapsed.error.code, 'invalid_arguments');

const resetProvider = invoke(['--profile', 'headless', 'config', 'prefs', '--provider', 'all', '--usage-board-collapsed-ledgers', 'none']);
assert.equal(resetProvider.result.usageSelectedProvider, '');
assert.deepEqual(resetProvider.result.usageBoardCollapsedLedgers, []);

const extended = invoke([
  '--profile', 'headless', 'config', 'prefs',
  '--taskbar-docked', 'false',
  '--taskbar-rings', 'false',
  '--auto-refresh-claude', 'true',
  '--max-rings', '9',
  '--provider-ring-mode', 'codex:5h',
  '--hide-dock-item', 'codex:test-card',
]);
assert.equal(extended.result.taskbarDocked, false);
assert.equal(extended.result.useTaskbarRings, false);
assert.equal(extended.result.autoRefreshClaudeOAuth, true);
assert.equal(extended.result.glassDockMaxRings, 9);
assert.equal(extended.result.dockRingProviderWindowModes.codex, '5h');
assert.ok(extended.result.hiddenDockItems.includes('codex:test-card'));

const cleared = invoke([
  '--profile', 'headless', 'config', 'prefs',
  '--provider-ring-mode', 'clear',
  '--clear-hidden-items',
]);
assert.deepEqual(cleared.result.dockRingProviderWindowModes, {});
assert.deepEqual(cleared.result.hiddenDockItems, []);

const badRevMove = invoke(['--profile', 'headless', 'mini', 'move', 'rate', '--expected-ui-revision', 'not-a-num'], 2);
assert.equal(badRevMove.error.code, 'invalid_arguments');
const moved = invoke(['--profile', 'headless', 'mini', 'move', 'rate', 'accounts']);
assert.equal(moved.result.changed, true);
assert.equal(moved.result.dockBlockOrder[0], 'rate');
const expOverflow = invoke(['--profile', 'headless', 'mini', 'overflow', 'expand']);
assert.equal(expOverflow.result.overflowMode, 'inline-expanded');
const badTimeout = invoke(['--timeout', '0', 'help'], 2);
assert.equal(badTimeout.error.code, 'invalid_arguments');

const modules = invoke(['--profile', 'headless', 'plugin', 'list']);
assert.ok(Array.isArray(modules.result) && modules.result.some(m => m.id === 'zgstokenbar.monitor.router'));
const enabledRouter = invoke(['--profile', 'headless', 'plugin', 'enable', 'zgstokenbar.monitor.router']);
assert.equal(enabledRouter.result.enabled, true);
assert.equal(enabledRouter.result.id, 'zgstokenbar.monitor.router');
assert.equal(enabledRouter.result.pluginId, 'zgstokenbar.monitor.router');
assert.ok(typeof enabledRouter.result.displayName === 'string' && enabledRouter.result.displayName.length > 0);
const disabledRouter = invoke(['--profile', 'headless', 'plugin', 'disable', 'zgstokenbar.monitor.router']);
assert.equal(disabledRouter.result.enabled, false);
assert.equal(disabledRouter.result.id, 'zgstokenbar.monitor.router');
assert.equal(disabledRouter.result.pluginId, 'zgstokenbar.monitor.router');

// Mini preview integer argument validation & v6 router project key support
const badHover = invoke(['mini', 'preview', 'hover', 'abc', '10'], 2);
assert.equal(badHover.error.code, 'invalid_arguments');
const badScroll = invoke(['mini', 'preview', 'scroll', 'nope'], 2);
assert.equal(badScroll.error.code, 'invalid_arguments');
const v6ProjectOffline = invoke(['router', 'project', 'ZGSProject_5'], 3);
assert.equal(v6ProjectOffline.error.code, 'app_not_running');
const badProjectKey = invoke(['router', 'project', '../escape'], 2);
assert.equal(badProjectKey.error.code, 'invalid_arguments');

const accountsHelp = invoke(['accounts', 'help']);
assert.ok(accountsHelp.result.some(line => line.includes('accounts quota')));
assert.ok(accountsHelp.result.some(line => line.includes('accounts subscription set')));

// Read-only accounts quota inspection (AGY + quota-rate-history backfill under isolated data root)
const quotaCachePath = path.join(data, 'quota-cache.json');
const rateHistoryPath = path.join(data, 'quota-rate-history.json');
const quotaCacheRaw = JSON.stringify({
  capturedAt: '2026-12-30T10:00:00Z',
  cards: [
    {
      key: 'antigravity.54cd034398',
      provider: 'antigravity',
      label: 'u***1@gmail.com',
      badge: 'Google AI Ultra',
      accent: '#739df5',
      active: true,
      selector: 'antigravity.54cd034398',
      source: 'agy-vault',
      capturedAt: '2026-12-30T10:00:00Z',
      windows: [
        {
          label: 'Gemini Models · 7d',
          usedPercent: 10,
          resetsAt: '2027-01-06T10:00:00Z',
          durationSeconds: 604800,
          previousReset: { remainingPercent: 45.5, capturedAt: '2026-12-29T09:00:00Z' },
        },
        {
          label: 'Claude and GPT models · 5h',
          usedPercent: 0,
          resetsAt: null,
          durationSeconds: 18000,
        },
      ],
    },
  ],
});
const rateHistoryRaw = JSON.stringify({
  version: 2,
  series: {
    'antigravity.54cd034398\u0000Claude/GPT · 5h': [
      { capturedAt: '2026-12-30T04:50:00Z', usedPercent: 32.4, resetsAt: '2026-12-30T05:00:00Z' },
      { capturedAt: '2026-12-30T05:10:00Z', usedPercent: 0, resetsAt: null },
    ],
  },
});
fs.writeFileSync(quotaCachePath, quotaCacheRaw);
fs.writeFileSync(rateHistoryPath, rateHistoryRaw);
const agyQuota = invoke(['--profile', 'headless', 'accounts', 'quota', '--provider', 'agy']);
assert.equal(agyQuota.result.provider, 'antigravity');
assert.equal(agyQuota.result.count, 1);
assert.equal(agyQuota.result.cards[0].windows[0].remainingPercent, 90);
assert.equal(agyQuota.result.cards[0].windows[0].previousReset.remainingPercent, 45.5);
assert.equal(agyQuota.result.cards[0].windows[1].remainingPercent, 100);
assert.equal(agyQuota.result.cards[0].windows[1].previousReset.remainingPercent, 67.6);
assert.equal(
  Date.parse(agyQuota.result.cards[0].windows[1].previousReset.capturedAt),
  Date.parse('2026-12-30T04:50:00Z'),
);
assert.equal(fs.readFileSync(quotaCachePath, 'utf8'), quotaCacheRaw);
assert.equal(fs.readFileSync(rateHistoryPath, 'utf8'), rateHistoryRaw);
const badQuotaProv = invoke(['--profile', 'headless', 'accounts', 'quota', '--provider', 'bogus'], 2);
assert.equal(badQuotaProv.error.code, 'invalid_arguments');

// plugin list must stay strictly read-only even on corrupt settings.json (no .corrupt.bak side effect)
const corruptData = path.join(fixture, 'corrupt-settings-data');
fs.mkdirSync(corruptData, { recursive: true });
fs.writeFileSync(path.join(corruptData, 'settings.json'), '{not-valid-json');
const corruptListRes = spawnSync(cli, ['--profile', 'headless', 'plugin', 'list', '--json'], {
  encoding: 'utf8',
  env: { ...env, ZGSTOKENBAR_DATA_DIRECTORY: corruptData },
  windowsHide: true,
  timeout: 15000,
});
assert.equal(corruptListRes.status, 0);
assert.equal(fs.existsSync(path.join(corruptData, 'settings.json.corrupt.bak')), false);
const subHelp = invoke(['accounts', 'subscription', 'help']);
assert.ok(subHelp.result.some(line => line.includes('--cycle none|monthly|yearly')));

const badSubEmail = invoke(['--profile', 'headless', 'accounts', 'subscription', 'set', '--id', 'user@example.com', '--until', '2027-01-15'], 2);
assert.equal(badSubEmail.error.code, 'invalid_arguments');
const badSubDate = invoke(['--profile', 'headless', 'accounts', 'subscription', 'set', '--id', 'antigravity.54cd034398', '--until', 'bad-date'], 2);
assert.equal(badSubDate.error.code, 'invalid_arguments');

const subSet = invoke(['--profile', 'headless', 'accounts', 'subscription', 'set', '--id', 'antigravity.54cd034398', '--until', '2027-01-15', '--cycle', 'monthly']);
assert.equal(subSet.result.action, 'set');
assert.equal(subSet.result.key, 'antigravity.54cd034398');
assert.equal(subSet.result.activeUntil, '2027-01-15');
assert.equal(subSet.result.renewCycle, 'monthly');
assert.equal(subSet.result.total, 1);

const subList = invoke(['--profile', 'headless', 'accounts', 'subscription', 'list', '--provider', 'agy']);
assert.equal(subList.result.total, 1);
assert.equal(subList.result.subscriptions[0].key, 'antigravity.54cd034398');
assert.equal(subList.result.subscriptions[0].renewCycle, 'monthly');

const subClear = invoke(['--profile', 'headless', 'accounts', 'subscription', 'clear', '--id', 'antigravity.54cd034398']);
assert.equal(subClear.result.removed, 1);
assert.equal(subClear.result.total, 0);

const futureData = path.join(fixture, 'future-schema-data');
fs.mkdirSync(futureData, { recursive: true });
const futurePath = path.join(futureData, 'settings.json');
const futurePayload = '{"schemaVersion":999,"locale":"zh-CN","usageBreakdownPeriod":"today"}';
fs.writeFileSync(futurePath, futurePayload);
const futureRes = spawnSync(cli, ['--profile', 'headless', 'config', 'prefs', '--period', 'all', '--json'], {
  encoding: 'utf8',
  env: { ...env, ZGSTOKENBAR_DATA_DIRECTORY: futureData },
  windowsHide: true,
  timeout: 15000,
});
assert.equal(futureRes.status, 4);
assert.equal(JSON.parse(futureRes.stdout).error.code, 'settings_unavailable');
assert.equal(fs.readFileSync(futurePath, 'utf8'), futurePayload);

console.log('PASS shipped CLI config prefs, envelope consistency, and future-schema protection');
