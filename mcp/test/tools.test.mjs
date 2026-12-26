import test from 'node:test';
import assert from 'node:assert/strict';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js';
import { createServer, definitions, invokeTool } from '../tools.mjs';

const targetId = 'A'.repeat(64) + '.' + 'B'.repeat(64);
const localId = 'local-' + 'a'.repeat(32);
const deviceId = 'D'.repeat(64);
const sessionId = 'C'.repeat(64);
const layoutId = '39d70e7c-8789-4e56-9171-e51aba956920';
const definition = name => definitions.find(tool => tool.name === name);
const success = request => ({ id: request.id, ok: true, targetId, machine: 'TEST-PC', rpcOk: true, data: {} });

test('real SDK handshake discovers typed tools and propagates no-session failure', async () => {
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair();
  const server = createServer(async request => ({ id: request.id, ok: false, data: null, error: 'not_connected', message: 'No connected computer.' }));
  const client = new Client({ name: 'test', version: '1' });
  try {
    await server.connect(serverTransport); await client.connect(clientTransport);
    const tools = (await client.listTools()).tools;
    assert.equal(tools.length, 23);
    assert.equal(tools.find(t => t.name === 'local_viewer_frame').annotations.readOnlyHint, true);
    for (const name of ['local_viewer_click', 'local_viewer_key']) {
      const tool = tools.find(t => t.name === name);
      assert.equal(tool.annotations.idempotentHint, false);
      assert.ok(['targetId', 'sessionId', 'frameId'].every(field => tool.inputSchema.required.includes(field)));
    }
    assert.equal(tools.find(t => t.name === 'local_status').annotations.readOnlyHint, true);
    assert.equal(tools.find(t => t.name === 'local_view').annotations.destructiveHint, false);
    const devices = tools.find(t => t.name === 'local_devices');
    assert.equal(devices.annotations.readOnlyHint, true);
    const connect = tools.find(t => t.name === 'local_connect');
    for (const tool of [devices, connect]) {
      assert.match(tool.description, /Windows PC/);
      assert.match(tool.description, /Android/);
    }
    assert.equal(connect.annotations.idempotentHint, false);
    assert.deepEqual(connect.inputSchema.required.sort(), ['deviceId', 'targetId']);
    const end = tools.find(t => t.name === 'local_end_support');
    assert.equal(end.annotations.destructiveHint, true);
    assert.deepEqual(end.inputSchema.required.sort(), ['role', 'sessionId', 'targetId']);
    for (const tool of tools.filter(t => t.name.startsWith('remote_android_'))) {
      assert.equal(tool.annotations.idempotentHint, false);
      assert.equal(tool.annotations.readOnlyHint, false);
      assert.ok(tool.inputSchema.required.includes('targetId'));
    }
    assert.equal(tools.find(t => t.name === 'remote_run').annotations.readOnlyHint, false);
    assert.equal(tools.find(t => t.name === 'remote_status').annotations.readOnlyHint, true);
    assert.ok(tools.find(t => t.name === 'remote_run').inputSchema.required.includes('targetId'));
    const result = await client.callTool({ name: 'remote_status', arguments: {} });
    assert.equal(result.isError, true);
    assert.equal(result.structuredContent.error, 'not_connected');
    const invalid = await client.callTool({ name: 'remote_run', arguments: { targetId, file: 'whoami.exe', arguments: [], timeoutSeconds: 999 } });
    assert.equal(invalid.isError, true);
  } finally { await client.close(); await server.close(); }
});

test('local tools use the running GUI and bind end support to the inspected role and session', async () => {
  for (const [operation, args] of [['local.status', {}], ['local.view', { view: 'give_control' }],
    ['local.devices', {}], ['local.connect', { deviceId }],
    ['local.end_support', { role: 'receiver', sessionId }]]) {
    const expected = operation === 'local.status' ? {} : { targetId: localId };
    const requests = [];
    const result = await invokeTool(definition(operation.replace('.', '_')), { ...expected, ...args }, async request => {
      requests.push(request);
      return { ...success(request), targetId: localId, data: { receiver: { sessionId } } };
    });
    assert.equal(result.isError, false);
    assert.deepEqual(requests, [{ id: result.structuredContent.id, operation, args, timeoutSeconds: operation === 'local.connect' ? 90 : 60, ...expected }]);
  }
});

test('local and remote IDs cannot cross boundaries and local tools reject unscoped actions', async () => {
  const end = { targetId: localId, role: 'controller', sessionId };
  for (const [name, input] of [['local_status', { targetId: localId }], ['remote_system', { targetId: localId }],
    ['local_devices', { targetId }], ['local_connect', { targetId, deviceId }],
    ['local_connect', { targetId: localId, deviceId: deviceId.toLowerCase() }], ['local_connect', { targetId: localId, deviceId, host: 'TEST-PC' }],
    ['local_view', { targetId, view: 'tray' }], ['local_view', { targetId: localId, view: 'pair' }],
    ['local_end_support', { ...end, sessionId: undefined }], ['local_end_support', { ...end, role: 'all' }],
    ['local_end_support', { ...end, force: true }]]) assert.equal(definition(name).schema.safeParse(input).success, false);
  for (const [name, input, reply] of [['local_status', {}, { targetId }], ['remote_status', {}, { targetId: localId }],
    ['local_connect', { targetId: localId, deviceId }, { targetId: 'local-' + 'b'.repeat(32) }],
    ['local_end_support', end, { targetId: 'local-' + 'b'.repeat(32) }], ['local_end_support', end, { targetId: localId, rpcOk: false }]]) {
    const result = await invokeTool(definition(name), input, async request => ({ ...success(request), ...reply }));
    assert.equal(result.structuredContent.error, 'invalid_reply');
  }
});

test('Windows viewer returns one image and rejects mismatched or invalid frame metadata', async () => {
  const frameId = 'a'.repeat(32);
  const input = { targetId: localId, sessionId };
  const metadata = { sessionId, frameId, encodedWidth: 1200, encodedHeight: 800, inputAllowed: true, signedOut: false };
  const frame = definition('local_viewer_frame');
  for (const override of [null, { sessionId: deviceId }, { frameId: frameId.toUpperCase() }, { data: '' }]) {
    const result = await invokeTool(frame, input, async request => {
      assert.equal(request.operation, 'local.viewer_frame');
      assert.equal(request.targetId, localId);
      assert.deepEqual(request.args, { sessionId });
      return { ...success(request), targetId: localId, data: { ...metadata, data: '/9j/2Q==', ...override } };
    });
    assert.equal(result.isError, !!override);
    assert.equal(result.content.length, override ? 1 : 2);
    assert.ok(!result.content[0].text.includes('/9j/2Q=='));
    if (!override) {
      assert.deepEqual(result.structuredContent.data, metadata);
      assert.deepEqual(result.content[1], { type: 'image', data: '/9j/2Q==', mimeType: 'image/jpeg' });
    }
  }
});

test('Windows viewer actions require a single confirmed input on the observed session and frame', async () => {
  const frameId = 'a'.repeat(32);
  const observed = { targetId: localId, sessionId, frameId };
  for (const [name, action] of [['click', { x: 0, y: 30 }], ['key', { key: 'tab' }]]) {
    const tool = definition('local_viewer_' + name);
    const input = { ...observed, ...action };
    for (const invalid of [{ targetId }, { sessionId: sessionId.toLowerCase() }, { frameId: undefined },
      { frameId: frameId.toUpperCase() }, { text: 'extra' }, { keys: ['tab'] },
      ...(name === 'click' ? [{ x: -1 }, { y: 0.1 }] : [{ key: 'ctrl' }, { key: '12' }, { key: ['a'] }])])
      assert.equal(tool.schema.safeParse({ ...input, ...invalid }).success, false);
    for (const override of [null, { applied: false }, { applied: undefined }, { sessionId: deviceId }, { frameId: 'b'.repeat(32) }]) {
      let calls = 0;
      const result = await invokeTool(tool, input, async request => {
        calls++;
        assert.equal(request.operation, 'local.viewer_' + name);
        assert.equal(request.targetId, localId);
        assert.deepEqual(request.args, { sessionId, frameId, ...action });
        return { ...success(request), targetId: localId, data: { sessionId, frameId, applied: true, ...override } };
      });
      assert.equal(calls, 1);
      assert.equal(result.isError, !!override);
    }
  }
});

test('saved reports need no live target and keep local evidence marked read-only', async () => {
  const result = await invokeTool(definition('remote_reports'), {}, async request => {
    assert.equal(request.targetId, undefined);
    assert.equal(request.operation, 'reports');
    return { ...success(request), targetId: 'local-reports', data: { reports: [{ id: 'a'.repeat(32) }] } };
  });
  assert.equal(result.isError, false);
  assert.equal(definition('remote_reports').readOnly, true);
});

test('command IDs, target and arguments survive mapping; nonzero and absent exits fail', async () => {
  const requestId = 'd3bf7695-1339-48e4-bf89-a784a1652b4e';
  for (const exitCode of [0, 7, undefined]) {
    const result = await invokeTool(definition('remote_run'), { targetId, requestId, file: 'tool.exe', arguments: ['a b', '"q"', '$var', 'é'] }, async request => {
      assert.equal(request.id, requestId); assert.equal(request.targetId, targetId);
      assert.equal(request.operation, 'maintenance.session');
      assert.deepEqual(request.args.arguments, ['a b', '"q"', '$var', 'é']);
      return { ...success(request), exitCode };
    });
    assert.equal(result.isError, exitCode !== 0);
  }
});

test('unexpected targets and RPC failures cannot look successful', async () => {
  for (const override of [{ targetId: 'wrong' }, { rpcOk: false }]) {
    const result = await invokeTool(definition('remote_system'), { targetId }, async request => ({ ...success(request), ...override }));
    assert.equal(result.isError, true); assert.equal(result.structuredContent.error, 'invalid_reply');
  }
});

test('screenshot preserves phone geometry without duplicating base64', async () => {
  const metadata = { capturedUtc: 'now', encodedWidth: 540, encodedHeight: 1200, geometry: { width: 1080, height: 2400, layoutId } };
  const result = await invokeTool(definition('remote_screenshot'), { targetId }, async request => ({ ...success(request), data: { data: '/9j/2Q==', ...metadata } }));
  assert.equal(result.isError, false);
  assert.equal(result.content[1].mimeType, 'image/jpeg');
  assert.equal(result.content[1].data, '/9j/2Q==');
  assert.deepEqual(result.structuredContent.data, metadata);
  assert.ok(!result.content[0].text.includes('/9j/2Q=='));
});

test('Android tools send one native action and require explicit input confirmation', async () => {
  const touch = { layoutId, x: 30, y: 120 };
  const gesture = { layoutId, strokes: [{ start: 0, duration: 200, points: [[30, 120], [100, 120]] }, { start: 0, duration: 200, points: [[300, 120], [200, 120]] }] };
  for (const [tool, input, operation, args] of [
    ['tap', touch, 'android.touch', { layoutId, strokes: [{ start: 0, duration: 80, points: [[30, 120]] }] }],
    ['swipe', { ...touch, endX: 0, endY: 300 }, 'android.touch', { layoutId, strokes: [{ start: 0, duration: 300, points: [[30, 120], [0, 300]] }] }],
    ['gesture', gesture, 'android.touch', gesture],
    ['text', { text: ' é ' }, 'android.text', { text: ' é ' }],
    ['key', { key: 'quick_settings' }, 'android.key', { key: 'quick_settings' }]
  ]) {
    const calls = [];
    const result = await invokeTool(definition('remote_android_' + tool), { targetId, ...input }, async request => {
      calls.push(request);
      return { ...success(request), data: { applied: true } };
    });
    assert.equal(result.isError, false);
    assert.equal(calls.length, 1);
    assert.equal(calls[0].targetId, targetId);
    assert.equal(calls[0].operation, operation);
    assert.deepEqual(calls[0].args, args);
  }
  for (const applied of [false, undefined]) {
    const result = await invokeTool(definition('remote_android_tap'), { targetId, ...touch }, async request => ({ ...success(request), data: { applied } }));
    assert.equal(result.isError, true);
  }
  assert.equal(definition('remote_android_tap').schema.safeParse({ targetId, x: 1, y: 2 }).success, false);
  assert.equal(definition('remote_android_gesture').schema.safeParse({ targetId, layoutId, strokes: [{ duration: 100, points: [[0, -1]] }] }).success, false);
  assert.equal(definition('remote_android_key').schema.safeParse({ targetId, key: 'unknown' }).success, false);
});

test('transfers map exact local and remote paths and retain verified hashes', async () => {
  for (const name of ['remote_upload', 'remote_download']) {
    const result = await invokeTool(definition(name), { targetId, localPath: 'C:\\some dir\\é.exe', remotePath: 'deployments/v1/é.exe' }, async request => {
      assert.equal(request.operation, name.slice(7));
      assert.equal(request.args.localPath, 'C:\\some dir\\é.exe');
      assert.equal(request.args.remotePath, 'deployments/v1/é.exe');
      return { ...success(request), data: { sha256: 'C'.repeat(64), size: 123 } };
    });
    assert.equal(result.isError, false); assert.equal(result.structuredContent.data.sha256, 'C'.repeat(64));
  }
});
