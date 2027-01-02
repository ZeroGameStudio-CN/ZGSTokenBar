import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

const [cli, fixture] = process.argv.slice(2);
if (!cli || !fixture) throw new Error('Expected published CLI path and fixture root.');
fs.mkdirSync(fixture, { recursive: true });
const data = path.join(fixture, 'isolated-data');
fs.mkdirSync(data, { recursive: true });
const env = { ...process.env, ZGSTOKENBAR_DATA_DIRECTORY: data };
for (const key of ['COCKPIT_TOOLS_DATA_DIR', 'CODEX_HOME', 'ANTIGRAVITY_DATA_DIR', 'CLAUDE_CONFIG_DIR', 'GROK_HOME', 'APPDATA', 'LOCALAPPDATA', 'USERPROFILE']) {
  env[key] = path.join(fixture, 'sandbox', key);
  fs.mkdirSync(env[key], { recursive: true });
}

function invoke(args, { expectedStatus = 0, extraEnv = {}, input = undefined } = {}) {
  const result = spawnSync(cli, [...args, '--json'], {
    encoding: 'utf8',
    env: { ...env, ...extraEnv },
    input,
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

// 1) Help & initial default-off status
const help = invoke(['accounts', 'mail-sync', 'help']);
assert.equal(help.command, 'accounts mail-sync help');
assert.ok(help.result.some(line => line.includes('accounts mail-sync configure')));

const initStatus = invoke(['--profile', 'headless', 'accounts', 'mail-sync', 'status']);
assert.equal(initStatus.result.enabled, false);
assert.equal(initStatus.result.configured, false);
assert.equal(initStatus.result.accounts.length, 0);

// Cross-subcommand and conflicting flags must fail closed with exit code 2
assert.equal(invoke(['--profile', 'headless', 'accounts', 'mail-sync', 'status', '--lookback-days', '7'], { expectedStatus: 2 }).error.code, 'invalid_arguments');
assert.equal(invoke(['--profile', 'headless', 'accounts', 'mail-sync', 'configure', '--enable', '--disable'], { expectedStatus: 2 }).error.code, 'invalid_arguments');
assert.equal(invoke(['--profile', 'headless', 'accounts', 'mail-sync', 'configure', '--dry-run'], { expectedStatus: 2 }).error.code, 'invalid_arguments');
assert.equal(invoke(['--profile', 'headless', 'accounts', 'mail-sync', 'remove', '--all', '--dry-run'], { expectedStatus: 2 }).error.code, 'invalid_arguments');
assert.equal(invoke(['--profile', 'headless', 'accounts', 'mail-sync', 'run', '--email', 'x@example.com'], { expectedStatus: 2 }).error.code, 'invalid_arguments');

// 2) Configure IMAP account via --password-env (never passes secret in argv) and verify DPAPI + masking
const secretPw = 'test-app-pw-1234';
const configured = invoke(
  [
    '--profile', 'headless', 'accounts', 'mail-sync', 'configure',
    '--email', 'primary.box@gmail.com',
    '--password-env', 'ZTB_TEST_IMAP_PW',
    '--proxy', '127.0.0.1:7897',
    '--interval-minutes', '45',
  ],
  { extraEnv: { ZTB_TEST_IMAP_PW: secretPw } },
);
assert.equal(configured.result.account.host, 'imap.gmail.com');
assert.equal(configured.result.account.port, 993);
assert.equal(configured.result.account.proxy, 'http://127.0.0.1:7897');
assert.equal(configured.result.account.hasPassword, true);
assert.ok(!JSON.stringify(configured).includes(secretPw), 'password must never leak in CLI JSON');
assert.ok(!JSON.stringify(configured).includes('primary.box@gmail.com'), 'raw email must be masked');
assert.equal(configured.result.status.enabled, true);
assert.equal(configured.result.status.pollMinutes, 45);
assert.ok(fs.existsSync(path.join(data, 'mail-sync.v1.dpapi')), 'DPAPI vault must be written');

// 3) Seed isolated quota-cache.json with two Antigravity accounts (matched by SHA-256 identityHash)
const sha256Upper = s => createHash('sha256').update(s.trim().toLowerCase()).digest('hex').toUpperCase();
const ultraHash = sha256Upper('ultra.member@gmail.com');
const cancelHash = sha256Upper('cancel.member@gmail.com');
fs.writeFileSync(
  path.join(data, 'quota-cache.json'),
  JSON.stringify({
    capturedAt: '2026-12-30T10:00:00Z',
    cards: [
      {
        provider: 'antigravity',
        key: 'antigravity.1111111111',
        selector: 'antigravity.1111111111',
        label: 'u***r@gmail.com',
        badge: 'Google AI Ultra',
        identityHash: ultraHash,
        windows: [],
      },
      {
        provider: 'antigravity',
        key: 'antigravity.2222222222',
        selector: 'antigravity.2222222222',
        label: 'c***r@gmail.com',
        badge: 'Google AI Ultra',
        identityHash: cancelHash,
        windows: [],
      },
    ],
  }),
);

// 4) Create offline fixture .eml directory (forwarded renewal + forwarded cancellation + noise)
const emlDir = path.join(fixture, 'eml-fixture');
fs.mkdirSync(emlDir, { recursive: true });
fs.writeFileSync(
  path.join(emlDir, '01-renew.eml'),
  [
    'From: Google Play <googleplay-noreply@google.com>',
    'To: primary.box@gmail.com',
    'X-Forwarded-For: ultra.member@gmail.com primary.box@gmail.com',
    'Subject: Your Google Play Order Receipt from Dec 22, 2026',
    'Date: Tue, 22 Dec 2026 08:00:00 +0000',
    'Content-Type: text/plain; charset=utf-8',
    '',
    'Item: Google AI Ultra (Monthly)',
    'Auto-renews on Jan 22, 2027',
  ].join('\r\n'),
);
fs.writeFileSync(
  path.join(emlDir, '02-cancel.eml'),
  [
    'From: Google Play <googleplay-noreply@google.com>',
    'To: primary.box@gmail.com',
    'Delivered-To: cancel.member@gmail.com',
    'Subject: Google Play Subscription Canceled',
    'Date: Thu, 24 Dec 2026 12:00:00 +0800',
    'Content-Type: text/plain; charset=utf-8',
    '',
    '您已取消 Google AI Ultra 订阅。',
    '有效期至 2027年1月19日，不会自动续订。',
  ].join('\r\n'),
);
fs.writeFileSync(
  path.join(emlDir, '03-noise.eml'),
  [
    'From: Google Play <googleplay-noreply@google.com>',
    'To: primary.box@gmail.com',
    'Subject: Your Google Play Order Receipt',
    'Date: Fri, 25 Dec 2026 10:00:00 +0000',
    '',
    'Item: YouTube Premium Monthly',
    'Auto-renews on Jan 25, 2027',
  ].join('\r\n'),
);

// 5) Dry-run must match both events without writing subscriptions
const dryRun = invoke([
  '--profile', 'headless', 'accounts', 'mail-sync', 'run',
  '--fixture', emlDir,
  '--fixture-email', 'primary.box@gmail.com',
  '--dry-run',
]);
assert.equal(dryRun.result.dryRun, true);
assert.equal(dryRun.result.checkedMessages, 3);
assert.equal(dryRun.result.matchedEvents, 2);
assert.equal(dryRun.result.updatedAccounts, 2);
const beforeSub = invoke(['--profile', 'headless', 'accounts', 'subscription', 'list']);
assert.equal(beforeSub.result.total, 0);

// 6) Real fixture sync applies both accounts and records non-secret state
const applied = invoke([
  '--profile', 'headless', 'accounts', 'mail-sync', 'run',
  '--fixture', emlDir,
  '--fixture-email', 'primary.box@gmail.com',
]);
assert.equal(applied.result.dryRun, false);
assert.equal(applied.result.updatedAccounts, 2);

const subs = invoke(['--profile', 'headless', 'accounts', 'subscription', 'list', '--provider', 'agy']);
assert.equal(subs.result.total, 2);
const ultraSub = subs.result.subscriptions.find(s => s.accountId === 'antigravity.1111111111');
const cancelSub = subs.result.subscriptions.find(s => s.accountId === 'antigravity.2222222222');
assert.equal(ultraSub.activeUntil, '2027-01-22');
assert.equal(ultraSub.renewCycle, 'monthly');
assert.equal(ultraSub.source, 'mail-sync');
assert.equal(cancelSub.activeUntil, '2027-01-19');
assert.equal(cancelSub.renewCycle, 'none');
assert.equal(cancelSub.source, 'mail-sync');

// Verify persisted files contain neither password nor raw email addresses
const settingsRaw = fs.readFileSync(path.join(data, 'settings.json'), 'utf8');
const stateRaw = fs.readFileSync(path.join(data, 'mail-sync-state.json'), 'utf8');
for (const forbidden of [secretPw, 'primary.box@gmail.com', 'ultra.member@gmail.com', 'cancel.member@gmail.com']) {
  assert.ok(!settingsRaw.includes(forbidden), `settings.json leaked ${forbidden}`);
  assert.ok(!stateRaw.includes(forbidden), `mail-sync-state.json leaked ${forbidden}`);
}

// 7) Remove account removes DPAPI vault and auto-disables mail sync
const removed = invoke(['--profile', 'headless', 'accounts', 'mail-sync', 'remove', '--all']);
assert.equal(removed.result.removed, 1);
assert.equal(removed.result.remaining, 0);
assert.ok(!fs.existsSync(path.join(data, 'mail-sync.v1.dpapi')));

const finalStatus = invoke(['--profile', 'headless', 'accounts', 'mail-sync', 'status']);
assert.equal(finalStatus.result.enabled, false);
assert.equal(finalStatus.result.configured, false);

console.log('PASS shipped CLI mail-sync configure, DPAPI vault, fixture sync, and cleanup');
