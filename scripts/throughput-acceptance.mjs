import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { appendFileSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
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
    encoding: 'utf8', windowsHide: true, timeout: 5000, stdio: ['ignore', 'pipe', 'pipe'] });
  if (proc.error) throw proc.error;
  const reply = JSON.parse(proc.stdout);
  assert.equal(proc.status === 0, reply.ok);
  return reply;
}
assert(call(['help']).result.commands.includes('window inspect'));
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
    await wait(180);
  } while (Date.now() < deadline);
  assert.fail('Timed out waiting for packaged throughput sample');
}
try {
  const active = await until(r => r.estimatedOutputTokensPerSecond > 0);
  assert.equal(active.outputRateWindowSeconds, 30);
  assert.equal(active.measuredOutputTokensPerSecond, 10);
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
  writeFileSync(rollout, '\n');
  const idle = await until(r => r.observedOutputTokensPerSecond == null);
  assert.equal(idle.measuredOutputTokensPerSecond, 0);
  assert.equal(idle.estimatedOutputTokensPerSecond, 0);
} finally {
  // A failed identity check must never send an exit command to a desktop instance.
  if (child.exitCode == null && inspect()) assert(call(['app', 'quit']).ok);
  const [code] = await exited;
  assert.equal(code, 0);
}
console.log('PASS packaged window inspect: PID, build, data root, measured + estimated, completion and idle');
