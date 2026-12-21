import test from 'node:test';
import assert from 'node:assert/strict';
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { register } from '../register.mjs';

test('portable installation preserves Codex settings and never duplicates or overwrites an existing RD server', t => {
  const home = mkdtempSync(join(tmpdir(), 'rd-codex-'));
  t.after(() => rmSync(home, { recursive: true }));
  const original = 'model = "example"\r\n[mcp_servers.other]\r\ncommand = "other"\r\n';
  writeFileSync(join(home, 'config.toml'), original);
  const args = [home, 'C:\\RD MCP\\node.exe', 'C:\\RD MCP\\server.mjs', 'C:\\RD\\RemoteDebugger.exe'];
  const { config, backup } = register(...args);
  const installed = readFileSync(config, 'utf8');
  assert.equal(readFileSync(backup, 'utf8'), original);
  assert.ok(installed.startsWith(original));
  assert.ok(installed.includes('command = ' + JSON.stringify(args[1])));
  assert.equal(register(...args).registration, 'unchanged');
  args[1] = 'D:\\New\\node.exe';
  assert.equal(register(...args).registration, 'merge_required');
  assert.equal(readFileSync(config, 'utf8'), installed);
});
