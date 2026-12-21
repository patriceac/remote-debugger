import { hostname, homedir } from 'node:os';
import { basename, isAbsolute, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Client } from '@modelcontextprotocol/sdk/client/index.js';
import { StdioClientTransport } from '@modelcontextprotocol/sdk/client/stdio.js';
import { definitions } from './tools.mjs';
import { register } from './register.mjs';

const client = new Client({ name: 'rd-local-check', version: '1' });
const serverPath = fileURLToPath(new URL('./server.mjs', import.meta.url));
let error = 'Supply the absolute path to the installed RemoteDebugger.exe.';
try {
  const exe = process.argv[2] ?? '';
  if (!isAbsolute(exe) || basename(exe).toLowerCase() !== 'remotedebugger.exe') throw new Error();
  error = 'Could not start the bundled Remote Debugger MCP server.';
  await client.connect(new StdioClientTransport({
    command: process.execPath, args: [serverPath],
    env: { REMOTE_DEBUGGER_EXE: exe }, stderr: 'ignore'
  }));
  error = 'The bundled MCP server or its tool list is incomplete.';
  const server = client.getServerVersion();
  const { tools } = await client.listTools();
  if (server?.name !== 'remote-debugger' || !server.version || tools.length !== definitions.length ||
      !definitions.every(d => tools.some(t => t.name === d.name))) throw new Error();
  error = 'Open the installed Remote Debugger on this PC and retry the local check.';
  const result = await client.callTool({ name: 'local_status', arguments: { timeoutSeconds: 10 } });
  const status = result.structuredContent;
  if (result.isError || status?.ok !== true || status.rpcOk !== true || !status.data?.version ||
      status.machine?.toUpperCase() !== (process.env.COMPUTERNAME || hostname()).toUpperCase()) throw new Error();
  error = 'Could not safely update the Codex configuration. Check its location and permissions.';
  const registration = process.argv[3] === '--install'
    ? register(process.env.CODEX_HOME || join(homedir(), '.codex'), process.execPath, serverPath, exe) : {};
  console.log(JSON.stringify({ ok: true, mcpVersion: server.version, desktopVersion: status.data.version,
    machine: status.machine, tools: tools.length, ...registration }));
} catch {
  console.error(JSON.stringify({ ok: false, error }));
  process.exitCode = 1;
} finally {
  await client.close();
}
