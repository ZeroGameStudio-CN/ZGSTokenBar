import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const read = path => fs.readFileSync(path, 'utf8');

test('local API is current-user named pipe with bounded strict frames', () => {
  const transport = [
    read('src/ZGSTokenBar.Transport.NamedPipe/ZgsNamedPipeServer.cs'),
    read('src/ZGSTokenBar.Transport.NamedPipe/ZgsNamedPipeClient.cs'),
    read('src/ZGSTokenBar.Transport.NamedPipe/PipeProtocol.cs'),
  ].join('\n');
  assert.match(transport, /ZGSTokenBar\.v1\.s\{sessionId\}/);
  assert.match(transport, /PipeOptions\.CurrentUserOnly/);
  assert.match(transport, /MaximumFrameBytes/);
  assert.doesNotMatch(transport, /HttpListener|TcpListener|localhost:/);
});

test('schemas remain valid JSON', () => {
  assert.doesNotThrow(() => JSON.parse(read('schemas/plugin-manifest.v1.json')));
  assert.doesNotThrow(() => JSON.parse(read('schemas/local-api.v1.json')));
});
