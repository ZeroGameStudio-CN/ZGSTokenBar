import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { utimesSync, appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { setTimeout as wait } from 'node:timers/promises';

const [cliPath, output] = process.argv.slice(2);
assert(cliPath && output, 'Expected packaged CLI and fresh output directory');
const cli = resolve(cliPath);
const app = join(dirname(cli), 'ZGSTokenBar.exe');
const buildId = createHash('sha256').update(readFileSync(app)).digest('hex');
const root = resolve(output);
mkdirSync(root);
const env = { ...process.env, ZTB_DISABLE_REFRESH: '1' };
for (const key of ['ZGSTOKENBAR_DATA_DIRECTORY', 'COCKPIT_TOOLS_DATA_DIR', 'CODEX_HOME',
  'ANTIGRAVITY_DATA_DIR', 'CLAUDE_CONFIG_DIR', 'GROK_HOME', 'APPDATA', 'LOCALAPPDATA', 'USERPROFILE']) {
  env[key] = join(root, key);
  mkdirSync(env[key]);
}
function call(args, overrides = {}) {
  const proc = spawnSync(cli, [...args, '--json'], { env: { ...env, ...overrides },
    encoding: 'utf8', windowsHide: true, timeout: 15000, stdio: ['ignore', 'pipe', 'pipe'] });
  if (proc.error) throw proc.error;
  const reply = JSON.parse(proc.stdout);
  assert.equal(proc.status === 0, reply.ok);
  return reply;
}
const commands = call(['help']).result.commands;
assert(commands.includes('window inspect'));
assert(commands.some(command => command.startsWith('mini preview ')));
writeFileSync(join(env.ZGSTOKENBAR_DATA_DIRECTORY, 'quota-cache.json'), JSON.stringify({
  cards: [{ key: 'codex.fixture', provider: 1, label: 'Codex', badge: 'pro', active: true,
    capturedAt: new Date().toISOString(), subscriptionActiveUntil: new Date(Date.now() + 86400000).toISOString(),
    creditsBalance: 0, resetCards: { availableCount: 0, applicableCount: 0 },
    windows: Array.from({ length: 6 }, (_, i) => ({
      label: i === 0 ? '5h' : i === 1 ? '7d' : 'quota-' + i,
      usedPercent: 22 + i, resetsAt: new Date(Date.now() + 3600000).toISOString(),
      durationSeconds: i === 1 ? 604800 : 18000,
    })) }],
}));
const sessions = join(env.CODEX_HOME, 'sessions');
mkdirSync(sessions);
const rollout = join(sessions, 'rollout-fixture.jsonl');
const start = Date.now();
const event = (offset, type, payload) => JSON.stringify({
  timestamp: new Date(start + offset).toISOString(), type, payload,
}) + '\n';
writeFileSync(rollout, event(-14000, 'event_msg', { type: 'task_started', turn_id: 'turn' })
  + event(-9000, 'response_item', { type: 'function_call', call_id: 'tool' })
  + event(-9000, 'token_usage_record', { response_id: 'recorded', model: 'example',
    usage: { output_tokens: 300 } })
  + event(-7000, 'response_item', { type: 'function_call_output', call_id: 'tool' }));

const child = spawn(app, ['--isolated-monitor'], { env, windowsHide: true, stdio: 'ignore' });
const exited = once(child, 'exit');
const inspect = () => {
  const reply = call(['window', 'inspect']);
  if (!reply.ok && reply.error.code === 'app_not_running') return null;
  assert(reply.ok);
  const r = reply.result;
  assert.equal(r.processId, child.pid);
  assert.equal(r.buildId.toLowerCase(), buildId);
  assert.equal(resolve(r.executable).toLowerCase(), app.toLowerCase());
  assert.equal(resolve(r.dataDirectory).toLowerCase(), env.ZGSTOKENBAR_DATA_DIRECTORY.toLowerCase());
  return r;
};
async function until(matches) {
  const deadline = Date.now() + 12000;
  do {
    assert.equal(child.exitCode, null);
    const result = inspect();
    if (result && matches(result)) return result;
    await wait(75);
  } while (Date.now() < deadline);
  assert.fail('Timed out waiting for packaged throughput sample');
}
try {
  const active = await until(r => r.estimatedOutputTokensPerSecond > 0);
  assert.equal(active.outputRateWindowSeconds, 30);
  assert.equal(active.measuredOutputTokensPerSecond, 10);
  assert.deepEqual(active.activeModels, [
    { label: 'example', providerId: 'codex', count: 1, generating: 1, tools: 0 },
  ]);
  const estimate = active.estimatedOutputTokensPerSecond;
  const seconds = (Date.parse(active.outputRateCapturedAt) - start + 7000) / 1000;
  assert(Math.abs(estimate - 60 * Math.min(1, seconds / 30)) < 0.003);
  assert(Math.abs(active.observedOutputTokensPerSecond - 10 - estimate) < 1e-6);
  const unrelated = call(['window', 'inspect'], { ZGSTOKENBAR_DATA_DIRECTORY: join(root, 'other') });
  assert.equal(unrelated.error?.code, 'app_not_running');
  appendFileSync(rollout, event(Date.now() - start, 'event_msg', { type: 'task_complete' }));
  const settled = await until(r => r.estimatedOutputTokensPerSecond === 0);
  assert.equal(settled.observedOutputTokensPerSecond, 10);
  assert.equal(settled.generatingSessionCount, 0);
  assert.deepEqual(settled.activeModels, []);

  // Verify AGY first-turn unknown model reports `pending: true` ("Pending", never "AGY"),
  // then transitions cleanly to "Neon" once PLANNER_RESPONSE records the model, and `finish` closes the turn.
  const agyLogs = join(env.ANTIGRAVITY_DATA_DIR, 'brain', 'agy-pending-fixture', '.system_generated', 'logs');
  mkdirSync(agyLogs, { recursive: true });
  const agyTranscript = join(agyLogs, 'transcript.jsonl');
  writeFileSync(agyTranscript, JSON.stringify({
    step_index: 0, type: 'USER_INPUT', status: 'DONE',
    created_at: new Date().toISOString(), content: 'hello agy',
  }) + '\n');
  const agyPending = await until(r => r.activeModels?.some(m => m.providerId === 'agy'));
  assert.deepEqual(agyPending.activeModels, [
    { label: 'Pending', providerId: 'agy', count: 1, generating: 1, tools: 0, pending: true },
  ]);
  appendFileSync(agyTranscript, JSON.stringify({
    step_index: 1, type: 'PLANNER_RESPONSE', status: 'RUNNING',
    created_at: new Date().toISOString(), model: 'gemini-4-neon-xhigh', output_tokens: 0, tool_calls: [],
  }) + '\n');
  const agyResolved = await until(r => r.activeModels?.some(m => m.label === 'Neon'));
  assert.deepEqual(agyResolved.activeModels, [
    { label: 'Neon', providerId: 'agy', count: 1, generating: 1, tools: 0 },
  ]);
  appendFileSync(agyTranscript, JSON.stringify({
    step_index: 1, type: 'PLANNER_RESPONSE', status: 'DONE',
    created_at: new Date().toISOString(), model: 'gemini-4-neon-xhigh', output_tokens: 0,
    tool_calls: [{ name: 'finish', args: { result: '{}' } }],
  }) + '\n' + JSON.stringify({
    step_index: 2, type: 'GENERIC', status: 'DONE',
    created_at: new Date().toISOString(),
  }) + '\n');
  const agyDone = await until(r => r.generatingSessionCount === 0 && r.toolsSessionCount === 0);
  assert.deepEqual(agyDone.activeModels, []);

  // Verify packaged binary resolves early AGY model via winsqlite3.dll from `conversations/<cid>.db`
  // before any PLANNER_RESPONSE exists, without leaving `-wal`/`-shm` sidecars on closed donor DBs.
  const agyConvsDir = join(env.ANTIGRAVITY_DATA_DIR, 'conversations');
  mkdirSync(agyConvsDir, { recursive: true });
  const stepMeta1535 = Buffer.from([0x58, 0xff, 0x0b]); // protobuf field 11 varint = 1535
  const writeAgyDb = (name) => {
    const dbPath = join(agyConvsDir, `${name}.db`);
    const db = new DatabaseSync(dbPath);
    db.exec('PRAGMA journal_mode=WAL; CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER NOT NULL, status INTEGER NOT NULL DEFAULT 0, metadata BLOB);');
    db.prepare('INSERT INTO steps (idx, step_type, status, metadata) VALUES (1, 15, 8, ?)').run(stepMeta1535);
    db.close();
    return dbPath;
  };
  const donorDbPath = writeAgyDb('agy-db-donor');
  const earlyDbPath = writeAgyDb('agy-db-early');
  const donorLogs = join(env.ANTIGRAVITY_DATA_DIR, 'brain', 'agy-db-donor', '.system_generated', 'logs');
  const earlyLogs = join(env.ANTIGRAVITY_DATA_DIR, 'brain', 'agy-db-early', '.system_generated', 'logs');
  mkdirSync(donorLogs, { recursive: true });
  mkdirSync(earlyLogs, { recursive: true });
  const donorTranscript = join(donorLogs, 'transcript.jsonl');
  const earlyTranscript = join(earlyLogs, 'transcript.jsonl');
  const donorTs = new Date(Date.now() - 40000).toISOString();
  writeFileSync(donorTranscript,
    JSON.stringify({ step_index: 0, type: 'USER_INPUT', status: 'DONE', created_at: donorTs, content: 'donor' }) + '\n' +
    JSON.stringify({ step_index: 1, type: 'PLANNER_RESPONSE', status: 'DONE', created_at: donorTs, model: 'gemini-4-neon-xhigh', output_tokens: 0, tool_calls: [] }) + '\n');
  writeFileSync(earlyTranscript,
    JSON.stringify({ step_index: 0, type: 'USER_INPUT', status: 'DONE', created_at: new Date().toISOString(), content: 'early' }) + '\n');
  const earlyResolved = await until(r => r.activeModels?.some(m => m.label === 'Neon' && m.count === 1));
  assert.deepEqual(earlyResolved.activeModels, [
    { label: 'Neon', providerId: 'agy', count: 1, generating: 1, tools: 0 },
  ]);
  assert.equal(existsSync(`${donorDbPath}-wal`), false, 'closed donor DB must not gain stray -wal');
  assert.equal(existsSync(`${donorDbPath}-shm`), false, 'closed donor DB must not gain stray -shm');
  assert.equal(existsSync(`${earlyDbPath}-wal`), false, 'closed early DB must not gain stray -wal');
  assert.equal(existsSync(`${earlyDbPath}-shm`), false, 'closed early DB must not gain stray -shm');
  writeFileSync(earlyTranscript, '\n');
  writeFileSync(donorTranscript, '\n');
  const afterEarlyClear = await until(r => r.generatingSessionCount === 0);
  assert.deepEqual(afterEarlyClear.activeModels, []);
  // Refresh the Codex sample right before preview hover checks so heavy host load across earlier
  // AGY polling assertions can never expire the initial [-14s, -9s] sample out of the 30s window.
  const previewNow = Date.now() - start;
  const previewEndMs = start + previewNow - 1000;
  appendFileSync(
    rollout,
    event(previewNow - 4000, 'event_msg', { type: 'task_started', turn_id: 'turn-preview' })
      + event(previewNow - 1000, 'token_usage_record', {
        response_id: 'recorded-preview',
        model: 'example',
        usage: { output_tokens: 300 },
      })
      + event(previewNow - 900, 'event_msg', { type: 'task_complete' }),
  );
  await until(r => Date.parse(r.recordedResponseAt) >= previewEndMs && r.measuredOutputTokensPerSecond >= 10);
  const preview = (...args) => {
    const command = call(['mini', 'preview', ...args]);
    assert(command.ok, JSON.stringify(command.error));
    return command.result;
  };
  assert.equal(preview('status').view, null);
  for (const [view, x, y, detail] of [
    ['rate', '80', '136', 'models'],
    ['rate', '120', '190', 'history'],
    ['rate', '353', '108', 'session'],
    ['rate', '100', '270', 'provider'],
    ['system', '100', '78', 'metric'],
    ['quota', '420', '121', 'quota'],
    ['router', '135', '80', 'overview'], // offline fixture
  ]) {
    assert.equal(preview('pin', view).pinned, true);
    const hovered = preview('hover', x, y);
    assert.equal(hovered.view, view);
    assert.equal(hovered.detail, detail);
    assert.equal(hovered.pinned, true);
    assert.equal(hovered.width, 640);
    assert.equal(hovered.height, 428);
    assert.deepEqual(inspect().preview, hovered);
    assert.equal(preview('clear').detail, 'overview');
  }
  assert.equal(call(['mini', 'preview', 'hover', '640', '428']).ok, false);
  const quota = preview('pin', 'quota');
  assert.equal(quota.quota.windows, 6);
  assert.equal(quota.quota.hasExpiry, true);
  assert.equal(quota.quota.hasCreditsInfo, true);
  assert.equal(quota.quota.hasResetCardsInfo, true);
  assert.equal(preview('hover', '125', '131').detail, 'subscription');
  assert.equal(preview('hover', '128', '320').detail, 'benefits');
  const tail = preview('scroll', '7');
  assert.equal(tail.offset,2);
  assert.equal(tail.totalRows,6);
  assert.equal(tail.visibleEnd,6);
  assert.equal(tail.canScrollDown,false);
  assert.equal(tail.canScrollUp,true);
  assert.equal(preview('scroll', '-7').offset, 0);
  assert.equal(preview('unpin').pinned, false);
  assert.equal(preview('scroll', '1').offset, 1);
  assert.equal(preview('scroll', '-1').offset, 0);
  preview('pin', 'quota');
  assert.equal(preview('click', '100', '100').pinned, false);
  assert.equal(preview('click', '100', '100').pinned, true);
  assert.equal(preview('click', '-1', '213').view, null);
  assert.equal(inspect().preview.pinned, false);
  assert.equal(preview('pin', 'system').view, 'system');
  assert.equal(preview('click', '330', '429').view, null);
  preview('pin', 'rate');
  assert.equal(preview('unpin').pinned, false);
  assert.equal(preview('hide').view, null);
  assert.equal(inspect().preview.pinned, false);
  writeFileSync(rollout, '\n');
  writeFileSync(agyTranscript, '\n');
  const idle = await until(r => r.observedOutputTokensPerSecond == null);
  assert.equal(idle.measuredOutputTokensPerSecond, 0);
  assert.equal(idle.estimatedOutputTokensPerSecond, 0);
} finally {
  // A failed identity check must never send an exit command to a desktop instance.
  try {
    if (child.exitCode == null && inspect()) {
      assert(call(['app', 'quit']).ok);
    }
  } catch {}
  const settled = await Promise.race([exited, wait(4000).then(() => null)]);
  if (settled == null && child.exitCode == null) {
    try { child.kill(); } catch {}
    await Promise.race([exited, wait(2000)]);
  } else if (settled != null) {
    assert.equal(settled[0], 0);
  }
}
console.log('PASS packaged window inspect: PID, build, data root, measured + estimated, completion, idle and native pin/hover state');

// Separate closed-instance and historical export contracts from the live timing fixture.
assert.equal(call(['app', 'status']).result.running, false);
const area = (...args) => call(['--profile', 'headless', 'mini', ...args]);
assert.equal(area('width', 'rate', '72').result.width, 72);
assert.equal(area('collapse', 'system').result.collapsed, true);
assert.equal(area('expand', 'system').result.collapsed, false);
assert.equal(area('width', 'other', '72').ok, false);
assert.equal(area('width', 'rate', '-4').ok, false);
const exportCsv = (name, ...opts) => {
  const dest = join(root, name + '.csv');
  const ret = call(['codex-usage', 'export', '--output', dest, ...opts]);
  if (!ret.ok) return ret;
  const rows = readFileSync(dest, 'utf8').trim().split(/\r?\n/).slice(1);
  assert.equal(ret.result.rows, rows.length);
  return rows.map(s => Number(s.split(',')[9]));
};
const date = new Date();
date.setHours(12, 0, 0, 0);
for (const [age, output] of [[0,400],[1,600],[10,200],[31,800]]) {
  const at = new Date(date);
  at.setDate(at.getDate()-age);
  if (!age) at.setTime(Date.now()-1000);
  const when = at.getTime()-start;
  const file = join(sessions, 'rollout-' + age + '.jsonl');
  writeFileSync(file, event(when-5000,'event_msg',{type:'task_started',turn_id:'row-'+age}) +
    event(when,'token_usage_record',{response_id:'id-'+age,model:'sample',usage:{input_tokens:1000,output_tokens:output}}) +
    event(when+1,'event_msg',{type:'task_complete'}));
  utimesSync(file, at, at);
}
assert.deepEqual(exportCsv('monthly', '--range','30d','--sort','output','--ascending'), [200,400,600]);
assert.deepEqual(exportCsv('retained','--range','retained','--sort','output','--ascending'), [200,400,600,800]);
assert.equal(exportCsv('bad','--range','bogus').ok,false);
assert.equal(exportCsv('bad-sort','--sort','bogus').ok,false);
assert.equal(exportCsv('bad-empty','--model').ok,false);
assert.equal(exportCsv('bad-repeat','--sort','output','--sort','date').ok,false);
const disable = id => call(['--profile','headless','plugin','disable',id]);
disable('zgstokenbar.usage.codex-local');
disable('zgstokenbar.provider.codex');
const disabledExportPath = join(root, 'disabled-export.csv');
const disabledExport = call(['codex-usage', 'export', '--output', disabledExportPath]);
assert.equal(disabledExport.ok, false);
assert.equal(disabledExport.error.code, 'data_unavailable');
assert.equal(existsSync(disabledExportPath), false);
const inactive = call(['codex-usage', 'summary']).result;
assert.equal(inactive.recentConversations,0);
assert.equal(inactive.liveRate.measuredTokS,0);
const second = spawn(app, ['--isolated-monitor'], { env, windowsHide: true, stdio: 'ignore' });
const secondExit = once(second,'exit');
let checked = false;
try {
  for(let i=0;i<90;i++) {
    const r=call(['window','inspect']);
    if(r.ok && r.result.processId===second.pid && r.result.buildId.toLowerCase()===buildId &&
      resolve(r.result.dataDirectory).toLowerCase()===env.ZGSTOKENBAR_DATA_DIRECTORY.toLowerCase()){
      checked=true;
      assert.equal(r.result.recentConversationCount,0);
      assert.equal(r.result.measuredOutputTokensPerSecond,0);
      assert(Array.isArray(r.result.healthIssues));
      break;
    }
    await wait(75);
  }
  assert(checked);
} finally {
  try {
    if (checked && second.exitCode == null) {
      assert(call(['app', 'quit']).ok);
    }
  } catch {}
  const settled = await Promise.race([secondExit, wait(4000).then(() => null)]);
  if (settled == null && second.exitCode == null) {
    try { second.kill(); } catch {}
    await Promise.race([secondExit, wait(2000)]);
  } else if (settled != null) {
    assert.equal(settled[0], 0);
  }
}
console.log('PASS isolated provider switches, Mini area settings, scoped status and retained CSV ordering');
