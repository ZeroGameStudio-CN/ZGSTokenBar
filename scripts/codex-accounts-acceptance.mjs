import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

const [cli, fixture] = process.argv.slice(2);
fs.mkdirSync(fixture);
const data = path.join(fixture, 'isolated data');
const source = path.join(fixture, 'accounts to import.json');
const other = path.join(fixture, 'second.json');
const env = { ...process.env, ZGSTOKENBAR_DATA_DIRECTORY: data };
const help = spawnSync(cli, ['help', '--json'], { encoding: 'utf8', env, windowsHide: true });
assert.ifError(help.error);
assert.equal(help.status, 0);
const commands = JSON.parse(help.stdout).result.commands;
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
assert.equal(call(['open'], 4).error.code, 'command_requires_desktop');
assert.equal(call(['tiers', '--set', 'pro,typo'], 2).error.code, 'invalid_arguments');
assert.equal(call(['tiers', '--set', 'free,pro'], 4).error.code, 'command_requires_desktop');
fs.unlinkSync(source);
fs.unlinkSync(other);
const now = new Date().toISOString();
fs.writeFileSync(path.join(data, 'quota-cache.json'), JSON.stringify({
  cards: [{ key: 'codex.legacykey', provider: 1, label: 'Codex', badge: 'pro', accent: '#10a37f', active: false,
    hasAccountIdentity: true, codexImport: 0, codexAccountSelector: selector(b), capturedAt: now,
    windows: [{ label: '5h', usedPercent: 37, resetsAt: new Date(Date.now() + 3600000).toISOString(), duration: '05:00:00' }] }],
  health: [], capturedAt: now,
}));
const quotas = call(['quota']).result.accounts;
const idle = quotas.find(row => row.id === selector(b));
assert.equal(idle.imported, true);
assert.equal(idle.active, false);
assert.equal(idle.status, 'observed');
assert.equal(idle.windows[0].usedPercent, 37);
assert.equal(idle.windows[0].remainingPercent, 63);
assert.equal(quotas.find(row => row.id === selector(a)).status, 'not_observed');
assert.equal(call(['remove', '--id', selector(a)]).result.changed, 1);
assert.equal(call(['remove', '--id', selector(a)]).result.changed, 0);
assert.deepEqual(call(['list']).result.accounts.map(row => row.id), [selector(b)]);
assert.equal(call(['remove', '--all'], 2).error.code, 'invalid_arguments');
assert.equal(call(['remove', '--id', selector(b)]).result.total, 0);
assert.equal(call(['quota']).result.total, 0);
assert.equal(fs.existsSync(vault), false);
console.log('PASS shipped Codex account commands, explicit selection, offline quota, idempotency and masked output');
