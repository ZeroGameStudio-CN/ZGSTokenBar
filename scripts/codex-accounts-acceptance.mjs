import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createCipheriv, createHash, randomBytes } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

const [cli, fixture] = process.argv.slice(2);
fs.mkdirSync(fixture);
const data = path.join(fixture, 'isolated data');
const cockpit = path.join(fixture, 'isolated cockpit');
const cockpitAccounts = path.join(cockpit, 'codex_accounts');
const source = path.join(fixture, 'accounts to import.json');
const other = path.join(fixture, 'second.json');
const env = { ...process.env, ZGSTOKENBAR_DATA_DIRECTORY: data, COCKPIT_TOOLS_DATA_DIR: cockpit };
for (const key of ['CODEX_HOME', 'ANTIGRAVITY_DATA_DIR', 'CLAUDE_CONFIG_DIR', 'GROK_HOME', 'APPDATA', 'LOCALAPPDATA', 'USERPROFILE']) {
  env[key] = path.join(fixture, 'sandbox', key);
  fs.mkdirSync(env[key], { recursive: true });
}
const help = spawnSync(cli, ['help', '--json'], { encoding: 'utf8', env, windowsHide: true, timeout: 15000 });
assert.ifError(help.error);
assert.equal(help.status, 0);
const commands = JSON.parse(help.stdout).result.commands;
assert.ok(commands.some(command => command.startsWith('accounts ')));
assert.ok(commands.some(command => command.startsWith('codex-accounts ')));
assert.ok(commands.some(command => command.startsWith('mini overflow ')));
const selector = id => 'codex.' + createHash('sha256').update('interactive:' + id).digest('hex').slice(0, 10);
const account = (id, token) => ({ type: 'codex', account_id: id, email: id + '@example.test', access_token: token,
  refresh_token: 'renewal-for-' + token, plan_type: 'pro' });
const a = 'first-private-identity', b = 'second-private-identity';
fs.writeFileSync(source, JSON.stringify([account(a, 'synthetic-first-secret'), { auth_mode: 'apikey', OPENAI_API_KEY: 'ignore-this-key' }]));
fs.writeFileSync(other, JSON.stringify(account(b, 'synthetic-second-secret')));
const call = (args, code = 0) => {
  const result = spawnSync(cli, ['--profile', 'headless', 'codex-accounts', ...args, '--json'],
    { encoding: 'utf8', env, windowsHide: true, timeout: 20000 });
  assert.ifError(result.error);
  assert.equal(result.status, code, result.stdout + result.stderr);
  assert.doesNotMatch(result.stdout + result.stderr, /synthetic-.*secret|renewal-for-|private-identity|ignore-this-key/);
  const envelope = JSON.parse(result.stdout);
  assert.equal(envelope.ok, code === 0);
  return envelope;
};
assert.ok(call(['--help']).result.some(line => line.includes('preview')));
assert.ok(call(['--help']).result.some(line => line.includes('previousReset')));
assert.equal(call(['list']).result.total, 0);
const files = ['--file', source, '--file', other];
const preview = call(['preview', ...files]).result;
assert.equal(preview.skipped, 1);
assert.deepEqual(preview.accounts.map(row => row.id).sort(), [selector(a), selector(b)].sort());
assert.equal(fs.existsSync(data), false);
call(['import', ...files], 2);
call(['import', ...files, '--all', '--id', selector(a)], 2);
call(['import', ...files, '--id', selector(a), '--id', selector('missing')], 2);
assert.equal(fs.existsSync(data), false);
const imported = call(['import', ...files, '--id', selector(b)]).result;
assert.equal(imported.changed, 1);
assert.equal(imported.refreshRequested, false);
assert.deepEqual(imported.accounts.map(row => row.id), [selector(b)]);
const vault = path.join(data, 'codex-imports.v1.dpapi');
const before = fs.readFileSync(vault);
assert.equal(call(['import', ...files, '--id', selector(b)]).result.changed, 0);
assert.deepEqual(before, fs.readFileSync(vault));
assert.equal(call(['import', ...files, '--all']).result.changed, 1);
assert.equal(call(['list', '--offset', '1']).result.accounts.length, 1);
assert.equal(call(['list', '--file', source], 2).error.code, 'invalid_arguments');
assert.equal(call(['preview', '--all'], 2).error.code, 'invalid_arguments');
assert.equal(call(['preview', '--id', selector(a)], 2).error.code, 'invalid_arguments');
assert.equal(call(['remove', '--file', source, '--id', selector(a)], 2).error.code, 'invalid_arguments');
assert.equal(call(['remove', '--id', selector(a), '--offset', '1'], 2).error.code, 'invalid_arguments');
assert.equal(call(['open'], 4).error.code, 'command_requires_desktop');
assert.equal(call(['tiers', '--set', 'pro,typo'], 2).error.code, 'invalid_arguments');
assert.equal(call(['tiers', '--set', 'free,pro'], 4).error.code, 'command_requires_desktop');
fs.unlinkSync(source);
fs.unlinkSync(other);
const now = new Date().toISOString();
const previousAt = new Date(Date.now() - 3_600_000).toISOString();
const previousReset = { remainingPercent: 0, capturedAt: previousAt };
fs.writeFileSync(path.join(data, 'quota-cache.json'), JSON.stringify({
  cards: [{ key: 'codex.legacykey', provider: 1, label: 'Codex', badge: 'pro', accent: '#10a37f', active: false,
    hasAccountIdentity: true, codexImport: 0, codexAccountSelector: selector(b), capturedAt: now,
    windows: [{ label: '5h', usedPercent: 37, resetsAt: new Date(Date.now() + 3600000).toISOString(), duration: '05:00:00' }] }],
  health: [], capturedAt: now,
  codexResetHistory: {
    [[selector(b), '5h', '180000000000'].join('\0')]: { plan: 'pro', capturedAt: now, usedPercent: 37, previousReset },
  },
}));
const quotas = call(['quota']).result.accounts;
const idle = quotas.find(row => row.id === selector(b));
assert.equal(idle.imported, true);
assert.equal(idle.active, false);
assert.equal(idle.status, 'observed');
assert.equal(idle.windows[0].usedPercent, 37);
assert.equal(idle.windows[0].remainingPercent, 63);
assert.equal(idle.windows[0].previousReset.remainingPercent, 0);
assert.equal(Date.parse(idle.windows[0].previousReset.capturedAt), Date.parse(previousAt));
assert.equal(quotas.find(row => row.id === selector(a)).status, 'not_observed');
const refills = [[selector(a), 98], [selector(b), 99]];
const localNow = new Date();
const todayLocal = `${localNow.getFullYear()}-${String(localNow.getMonth() + 1).padStart(2, '0')}-${String(localNow.getDate()).padStart(2, '0')}`;
const resetIso = new Date(Date.now() + 86400000).toISOString();
const prevResetIso = new Date(Date.now() - 6 * 86400000).toISOString();
fs.writeFileSync(path.join(data, 'codex-quota-token-history.json'), JSON.stringify({
  schemaVersion: 1,
  series: [
    {
      cardKey: selector(a), windowLabel: '7d', durationTicks: 6048000000000,
      currentResetsAt: resetIso, currentMinUsedPercent: 93, currentMaxUsedPercent: 100,
      currentObservedTokens: 3_042_900_000, currentLastObservedAt: now,
      currentSources: [{ sourceKey: 'profile-lifetime', lastCapturedAt: now, lastTotalTokens: 100_000_000_000 }],
      currentActiveSource: 'profile-lifetime', currentActiveObservedTokens: 3_042_900_000,
      completedCycleCount: 1, capacityTokenSum: 43_470_000_000, maxCapacityTokens: 43_470_000_000,
      calibration: {
        version: 2,
        plan: 'pro',
        current: {
          resetsAt: resetIso,
          closedSpanPercent: 15,
          closedRuns: 1,
          observedTokens: 855_000_000,
          coversCycleStart: true,
          currentCapacityTokens: 5_700_000_000,
          currentCapacityUsd: 11_000,
          capacityTokensMin: 5_343_750_000,
          capacityTokensMax: 6_107_142_857,
          capacityUsdMin: 10_312.5,
          capacityUsdMax: 11_785.71,
          preliminary: false,
          models: [
            { model: 'gpt-6.3-astra', spanPercent: 15, capacityTokens: 5_700_000_000, capacityUsd: 11_000 },
          ],
          updatedAt: now,
        },
        samples: [
          {
            resetsAt: prevResetIso, spanPercent: 99, capacityTokens: 3_840_000_000, capacityUsd: 7_596,
            models: [{ model: 'gpt-6.3-astra', spanPercent: 99, capacityTokens: 3_840_000_000, capacityUsd: 7_596 }],
            updatedAt: now,
          },
          {
            resetsAt: resetIso, spanPercent: 15, capacityTokens: 5_700_000_000, capacityUsd: 11_000,
            models: [{ model: 'gpt-6.3-astra', spanPercent: 15, capacityTokens: 5_700_000_000, capacityUsd: 11_000 }],
            updatedAt: now,
          },
        ],
      },
    },
    {
      cardKey: selector(b), windowLabel: '7d', durationTicks: 6048000000000,
      currentResetsAt: resetIso, currentMinUsedPercent: 0, currentMaxUsedPercent: 1,
      currentObservedTokens: 368_500_000, currentLastObservedAt: now,
      currentSources: [{ sourceKey: 'profile-lifetime', lastCapturedAt: now, lastTotalTokens: 50_000_000_000 }],
      currentActiveSource: 'profile-lifetime', currentActiveObservedTokens: 368_500_000,
      completedCycleCount: 1, capacityTokenSum: 43_470_000_000, maxCapacityTokens: 43_470_000_000,
      calibration: {
        version: 2,
        plan: 'pro',
        current: {
          resetsAt: resetIso,
          closedSpanPercent: 2,
          closedRuns: 1,
          observedTokens: 80_000_000,
          coversCycleStart: true,
          preliminary: false,
          updatedAt: now,
        },
        samples: [
          {
            resetsAt: prevResetIso, spanPercent: 99, capacityTokens: 3_640_000_000, capacityUsd: 6_879,
            models: [{ model: 'gpt-6.3-astra', spanPercent: 99, capacityTokens: 3_640_000_000, capacityUsd: 6_879 }],
            updatedAt: now,
          },
        ],
      },
    },
  ],
}));
fs.writeFileSync(path.join(data, 'quota-cache.json'), JSON.stringify({
  cards: refills.map(([id], idx) => ({ key: id, provider: 1, label: 'Codex', badge: 'pro', accent: '#10a37f', active: false,
    hasAccountIdentity: true, codexImport: 0, codexAccountSelector: id, capturedAt: now,
    accountTodayTokens: idx === 0 ? 831_150_000 : 1_708_840_000,
    accountTodayDate: todayLocal,
    accountTodaySource: 'local-jsonl',
    accountLifetimeTokens: idx === 0 ? 100_000_000_000 : 50_000_000_000,
    windows: [{ label: '7d', usedPercent: 0, resetsAt: resetIso, duration: '7.00:00:00' }] })),
  health: [], capturedAt: now,
  codexResetHistory: Object.fromEntries(refills.map(([id, remainingPercent]) => [
    [id, '7d', '6048000000000'].join('\0'),
    { plan: 'pro', capturedAt: now, usedPercent: 0, previousReset: { remainingPercent, capturedAt: previousAt } },
  ])),
}));
const full = call(['quota']).result.accounts;
for (const [idx, [id, remaining]] of refills.entries()) {
  const row = full.find(item => item.id === id);
  const [window] = row.windows;
  assert.equal(window.remainingPercent, 100);
  assert.equal(window.previousReset.remainingPercent, remaining);
  assert.equal(Date.parse(window.previousReset.capturedAt), Date.parse(previousAt));
  assert.equal(row.accountTodayTokens, idx === 0 ? 831_150_000 : 1_708_840_000);
  assert.equal(row.accountTodayDate, todayLocal);
  assert.equal(row.accountTodaySource, 'local-jsonl');
  if (idx === 0) {
    assert.equal(window.tokenEstimate.source, 'jsonl-closed-bucket');
    assert.equal(window.tokenEstimate.currentCapacityTokens, 5_700_000_000);
    assert.equal(window.tokenEstimate.currentCapacityUsd, 11_000);
    assert.equal(window.tokenEstimate.medianCapacityTokens, 4_770_000_000);
    assert.equal(window.tokenEstimate.calibratedAverageUsd, 9_298);
    assert.equal(window.tokenEstimate.modelEstimates.length, 1);
    assert.equal(window.tokenEstimate.modelEstimates[0].model, 'gpt-6.3-astra');
    assert.equal(window.tokenEstimate.modelEstimates[0].averageCapacityTokens, 4_770_000_000);
    assert.equal(window.tokenEstimate.planBaseline.cycles, 3);
    assert.equal(window.tokenEstimate.planBaseline.accounts, 2);
    assert.equal(window.tokenEstimate.planBaseline.averageCapacityUsd, 8_491.67);
    assert.equal(window.tokenEstimate.planBaseline.models[0].averageCapacityTokens, 4_393_333_333);
    assert.equal(window.estimated100PercentUsd, 11_000);
  } else {
    assert.equal(window.tokenEstimate.source, 'jsonl-closed-bucket');
    assert.equal(window.tokenEstimate.currentCapacityTokens, undefined);
    assert.equal(window.tokenEstimate.medianCapacityTokens, 3_640_000_000);
    assert.equal(window.tokenEstimate.medianCapacityUsd, 6_879);
    assert.equal(window.tokenEstimate.calibratedAverageUsd, 6_879);
    assert.equal(window.tokenEstimate.planBaseline.cycles, 3);
    assert.equal(window.tokenEstimate.planBaseline.accounts, 2);
    assert.equal(window.estimated100PercentUsd, 6_879);
  }
}
assert.equal(call(['remove', '--id', selector(a)]).result.changed, 1);
assert.equal(call(['remove', '--id', selector(a)]).result.changed, 0);
assert.deepEqual(call(['list']).result.accounts.map(row => row.id), [selector(b)]);
assert.equal(call(['remove', '--all'], 2).error.code, 'invalid_arguments');
assert.equal(call(['remove', '--id', selector(b)]).result.total, 0);
assert.equal(call(['quota']).result.total, 0);
assert.equal(fs.existsSync(vault), false);

fs.mkdirSync(cockpitAccounts, { recursive: true });
const cockpitKey = randomBytes(32);
const inactiveIndex = ['idle', 'other'].map(id => ({ id, plan_type: 'pro', subscription_active_until: '2025-01-01' }));
fs.writeFileSync(path.join(cockpit, 'codex_accounts.json'), JSON.stringify({ accounts: inactiveIndex }));
fs.writeFileSync(path.join(cockpit, 'secure-account-storage.key'), cockpitKey.toString('base64'));
for (const item of inactiveIndex) {
  const nonce = randomBytes(12);
  const cipher = createCipheriv('aes-256-gcm', cockpitKey, nonce);
  const login = account(item.id + '-private-identity', 'synthetic-cockpit-secret');
  const body = { ...item, account_id: login.account_id, email: login.email,
    tokens: { access_token: login.access_token, id_token: 'fixture-identity', refresh_token: login.refresh_token } };
  const ciphertext = Buffer.concat([cipher.update(JSON.stringify(body)), cipher.final(), cipher.getAuthTag()]);
  fs.writeFileSync(path.join(cockpitAccounts, item.id + '.json'), JSON.stringify({
    version: 1, kind: 'codex', algorithm: 'AES-256-GCM', nonce: nonce.toString('base64'), ciphertext: ciphertext.toString('base64'),
  }));
}
const cockpitPreview = call(['preview']).result;
assert.equal(cockpitPreview.total, 2);
assert.ok(cockpitPreview.accounts.every(row => row.source === 'cockpit' && !row.imported));
assert.equal(fs.existsSync(vault), false);
assert.equal(call(['sync'], 2).error.code, 'invalid_arguments');
assert.equal(call(['sync', '--id', selector('missing')], 2).error.code, 'account_not_found');
assert.equal(fs.existsSync(vault), false);
const chosen = selector('idle-private-identity');
const sync = call(['sync', '--id', chosen]).result;
assert.equal(sync.changed, 1);
assert.deepEqual(sync.accounts.map(row => [row.id, row.source]), [[chosen, 'cockpit']]);
assert.equal(call(['sync', '--id', chosen]).result.changed, 0);
assert.equal(call(['quota']).result.accounts.find(row => row.id === chosen).status, 'not_observed');
assert.equal(call(['sync', '--all']).result.changed, 1);
assert.equal(call(['list']).result.total, 2);
assert.equal(call(['remove', '--id', chosen]).result.total, 1);
const rawCli = (args, code) => {
  const result = spawnSync(cli, [...args, '--json'], { encoding: 'utf8', env, windowsHide: true, timeout: 10000 });
  assert.ifError(result.error);
  assert.equal(result.status, code, result.stdout + result.stderr);
};
rawCli(['cockpit-accounts', '--bogus'], 2);
rawCli(['router', '--help'], 0);
rawCli(['router', 'verify', 'unexpected'], 2);
rawCli(['router', 'godot', 'unexpected'], 2);
{
  const godotEnv = { ...env, ZGS_GODOT_ADMISSION_SCOPE: 'off' };
  const godotRes = spawnSync(cli, ['router', 'godot', '--json'], {
    encoding: 'utf8',
    env: godotEnv,
    windowsHide: true,
    timeout: 10000,
  });
  assert.ifError(godotRes.error);
  assert.equal(godotRes.status, 0, godotRes.stdout + godotRes.stderr);
  const envJson = JSON.parse(godotRes.stdout);
  assert.equal(envJson.ok, true);
  assert.equal(envJson.command, 'router godot');
  assert.equal(envJson.result.available, false);
  assert.equal(envJson.result.scope, 'off');
  assert.equal(envJson.result.activeCount, 0);
  assert.equal(envJson.result.queuedCount, 0);
}

// Multi-provider independent DPAPI vault (`accounts`) & Cockpit-CLI-free import acceptance
const callAccounts = (args, code = 0) => {
  const result = spawnSync(cli, ['--profile', 'headless', 'accounts', ...args, '--json'],
    { encoding: 'utf8', env, windowsHide: true, timeout: 20000 });
  assert.ifError(result.error);
  assert.equal(result.status, code, result.stdout + result.stderr);
  assert.doesNotMatch(result.stdout + result.stderr, /synthetic-.*secret|ghu_synthetic_|tok-agy-|tok-grok-|tok-cursor-|private-vault-identity/);
  const envelope = JSON.parse(result.stdout);
  assert.equal(envelope.ok, code === 0);
  return envelope;
};
assert.ok(callAccounts(['help']).result.some(line => line.includes('--from-cockpit')));
assert.equal(callAccounts(['list']).result.total, 0);

const writeEnc = (relDir, id, kind, body) => {
  const dir = path.join(cockpit, relDir);
  fs.mkdirSync(dir, { recursive: true });
  const nonce = randomBytes(12);
  const cipher = createCipheriv('aes-256-gcm', cockpitKey, nonce);
  const ct = Buffer.concat([cipher.update(JSON.stringify(body)), cipher.final(), cipher.getAuthTag()]);
  fs.writeFileSync(path.join(dir, id + '.json'), JSON.stringify({
    version: 1, kind, algorithm: 'AES-256-GCM', nonce: nonce.toString('base64'), ciphertext: ct.toString('base64'),
  }));
};
const fixtureSecretToken = tag => `tok-${tag}-secret`;
fs.writeFileSync(path.join(cockpit, 'accounts.json'), JSON.stringify({ accounts: [{ id: 'agy_u1' }, { id: 'agy_e1' }] }));
writeEnc('accounts', 'agy_u1', 'antigravity', {
  id: 'agy_u1', email: 'private-vault-identity-u1@example.test',
  token: { access_token: fixtureSecretToken('agy-u1'), refresh_token: 'synthetic-agy-u1-secret', oauth_client_key: 'antigravity_unified' },
  quota: { subscription_tier: 'g1-ultra-tier' },
});
writeEnc('accounts', 'agy_e1', 'antigravity', {
  id: 'agy_e1', email: 'private-vault-identity-e1@example.test',
  token: { access_token: fixtureSecretToken('agy-e1'), refresh_token: 'synthetic-agy-e1-secret', oauth_client_key: 'antigravity_enterprise' },
  quota: { subscription_tier: 'g1-pro-tier' },
});
fs.writeFileSync(path.join(cockpit, 'github_copilot_accounts.json'), JSON.stringify({ accounts: [{ id: 'gh_1' }] }));
writeEnc('github_copilot_accounts', 'gh_1', 'github_copilot', {
  id: 'gh_1', github_login: 'private-vault-identity-gh', github_access_token: 'ghu_synthetic_copilot', copilot_plan: 'individual',
});
fs.writeFileSync(path.join(cockpit, 'grok_accounts.json'), JSON.stringify({ accounts: [{ id: 'grk_1' }] }));
writeEnc('grok_accounts', 'grk_1', 'grok', {
  id: 'grk_1', email: 'private-vault-identity-grk@example.test', access_token: fixtureSecretToken('grok'), refresh_token: 'synthetic-grok-secret',
});
fs.writeFileSync(path.join(cockpit, 'cursor_accounts.json'), JSON.stringify({ accounts: [{ id: 'cur_1' }] }));
writeEnc('cursor_accounts', 'cur_1', 'cursor', {
  id: 'cur_1', email: 'private-vault-identity-cur@example.test', cursor_auth_token: fixtureSecretToken('cursor'), membership_type: 'pro',
});

const provVault = path.join(data, 'provider-accounts.v1.dpapi');
const accPreview = callAccounts(['preview']).result;
assert.equal(accPreview.total, 5);
assert.ok(accPreview.accounts.every(r => !r.imported && r.source === 'cockpit'));
assert.equal(fs.existsSync(provVault), false);
assert.equal(callAccounts(['preview', '--provider', 'antigravity']).result.total, 2);
callAccounts(['import', '--all'], 2);
callAccounts(['import', '--from-cockpit'], 2);
callAccounts(['list', '--provider', 'bogus'], 2);
callAccounts(['list', '--all'], 2);
callAccounts(['remove', '--all'], 2);

const accImported = callAccounts(['import', '--from-cockpit', '--all']).result;
assert.equal(accImported.changed, 5);
assert.equal(accImported.total, 5);
assert.equal(fs.existsSync(provVault), true);
const provVaultBytes = fs.readFileSync(provVault);
assert.equal(callAccounts(['import', '--from-cockpit', '--all']).result.changed, 0);
assert.deepEqual(provVaultBytes, fs.readFileSync(provVault));

const standaloneFile = path.join(fixture, 'standalone-copilot.json');
fs.writeFileSync(standaloneFile, JSON.stringify({
  github_login: 'private-vault-identity-file',
  github_access_token: 'ghu_synthetic_standalone',
  copilot_plan: 'pro',
}));
const fileImp = callAccounts(['import', '--file', standaloneFile, '--provider', 'copilot', '--all']).result;
assert.equal(fileImp.changed, 1);
assert.equal(callAccounts(['list', '--provider', 'copilot']).result.total, 2);

// Legacy `cockpit-accounts sync` works natively with zero `cockpit-cli-bundled.exe` installed.
const cockpitSyncRes = spawnSync(cli, ['--profile', 'headless', 'cockpit-accounts', 'sync', '--json'],
  { encoding: 'utf8', env, windowsHide: true, timeout: 20000 });
assert.ifError(cockpitSyncRes.error);
assert.equal(cockpitSyncRes.status, 0, cockpitSyncRes.stdout + cockpitSyncRes.stderr);
const cockpitSyncEnv = JSON.parse(cockpitSyncRes.stdout);
assert.equal(cockpitSyncEnv.ok, true);
assert.equal(cockpitSyncEnv.result.importedToVault, 5);

const allSavedIds = callAccounts(['list']).result.accounts.map(r => r.id);
assert.equal(allSavedIds.length, 6);
const removeArgs = allSavedIds.flatMap(id => ['--id', id]);
const accRemoved = callAccounts(['remove', ...removeArgs]).result;
assert.equal(accRemoved.total, 0);
assert.equal(accRemoved.changed, 6);
assert.equal(fs.existsSync(provVault), false);

console.log('PASS shipped Codex & multi-provider vault commands, Cockpit-free sync, JSON import, quota and masked output');
