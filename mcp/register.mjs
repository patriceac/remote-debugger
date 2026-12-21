import { constants, copyFileSync, existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

// Only append a new server. Let Codex merge any existing custom policy or environment.
export function register(home, node, server, exe) {
  const file = join(home, 'config.toml');
  const existing = existsSync(file) ? readFileSync(file, 'utf8') : '';
  const block = [
    '[mcp_servers.remote-debugger]',
    'command = ' + JSON.stringify(node),
    'args = [' + JSON.stringify(server) + ']',
    'startup_timeout_sec = 20.0',
    'tool_timeout_sec = 330.0',
    '',
    '[mcp_servers.remote-debugger.env]',
    'REMOTE_DEBUGGER_EXE = ' + JSON.stringify(exe)
  ].join(existing.includes('\r\n') ? '\r\n' : '\n');
  if (existing.includes(block)) return { config: file, registration: 'unchanged' };
  if (existing.includes('remote-debugger') || /^\s*mcp_servers\s*=/m.test(existing))
    return { config: file, registration: 'merge_required', block };
  mkdirSync(home, { recursive: true });
  const backup = existsSync(file) ? file + '.before-rd-' + Date.now() : undefined;
  if (backup) copyFileSync(file, backup, constants.COPYFILE_EXCL);
  const tmp = file + '.rd-' + process.pid;
  writeFileSync(tmp, existing + (existing ? '\n\n' : '') + block + '\n', { flag: 'wx', mode: 0o600 });
  if (backup ? readFileSync(file, 'utf8') !== existing : existsSync(file)) throw new Error('Config changed during registration.');
  renameSync(tmp, file);
  return { config: file, backup, registration: 'installed' };
}
