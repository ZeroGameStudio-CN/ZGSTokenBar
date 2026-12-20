import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const read = path => fs.readFileSync(path, 'utf8');

test('local API is current-user named pipe with bounded strict frames', () => {
  const transport = read('src/ZGSTokenBar.Core/Ipc/PipeTransport.cs');
  assert.match(transport, /ZGSTokenBar\.v1\.s\{sessionId\}/);
  assert.match(transport, /PipeOptions\.CurrentUserOnly/);
  assert.match(transport, /MaximumFrameBytes/);
  assert.doesNotMatch(transport, /HttpListener|TcpListener|localhost:/);
});
