import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const read = path => fs.readFileSync(path, 'utf8');

test('local API is current-session named pipe with remote-client rejection and bounded strict frames', () => {
  const transport = read('crates/zgs-core/src/ipc.rs');
  assert.match(transport, /ZGSTokenBar\.v1\.s\{sid\}/);
  assert.match(transport, /reject_remote_clients\(true\)/);
  assert.match(transport, /MAX_FRAME_BYTES/);
  assert.doesNotMatch(transport, /HttpListener|TcpListener|localhost:/);
});
