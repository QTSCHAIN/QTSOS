// Local-only CLI smoke test using Node's native WebSocket client (Node >= 22).
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import http from 'node:http';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

const [binaryArg, genesisArg] = process.argv.slice(2);
if (!binaryArg || !genesisArg) throw new Error('Usage: node websocket_smoke.mjs <qtsos-binary> <local-genesis-chain-188868.json>');
const binary = resolve(binaryArg);
const genesis = JSON.parse(await readFile(genesisArg, 'utf8'));
assert.equal(genesis.config.chainId, 188868, 'This smoke test accepts only the isolated test chain 188868');
const capabilities = spawnSync(binary, ['capabilities'], { encoding: 'utf8' });
assert.equal(capabilities.status, 0, capabilities.stderr);
const services = JSON.parse(capabilities.stdout).services;
assert.equal(services.websocket_json_rpc, true);
assert.deepEqual(services.websocket_subscriptions, ['newHeads', 'logs', 'newPendingTransactions']);

function deadline(promise, milliseconds = 8000) {
  let timer;
  return Promise.race([promise, new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error('local smoke test timed out')), milliseconds);
  })]).finally(() => clearTimeout(timer));
}
const root = await mkdtemp(join(tmpdir(), 'qtsos-websocket-cli-'));
let child;
let socket;
let stderr = '';
let report;
try {
  const genesisPath = join(root, 'genesis.json');
  await writeFile(genesisPath, JSON.stringify(genesis));
  child = spawn(binary, ['run', '--genesis', genesisPath, '--chain-dir', join(root, 'chain'),
    '--node-dir', join(root, 'network'), '--network-id', '188868',
    '--http-listen', '127.0.0.1:0', '--p2p-listen', '127.0.0.1:0', '--run-seconds', '30',
    '--http-cors-origin', '*', '--ws-max-connections', '1', '--ws-max-subscriptions', '1',
    '--ws-max-total-subscriptions', '2', '--ws-queue-messages', '4', '--ws-queue-bytes', '65536',
    '--ws-send-timeout-seconds', '1'], { stdio: ['ignore', 'pipe', 'pipe'] });
  child.stderr.on('data', chunk => { stderr = (stderr + chunk).slice(-16384); });
  const startup = await deadline(new Promise((accept, reject) => {
    let buffer = '';
    child.once('error', reject);
    child.once('exit', () => reject(new Error(`node exited before startup: ${stderr}`)));
    child.stdout.on('data', chunk => {
      buffer += chunk;
      try { accept(JSON.parse(buffer)); } catch (error) { if (!(error instanceof SyntaxError)) reject(error); }
    });
  }));
  assert.match(startup.http, /^127\.0\.0\.1:\d+$/);
  assert.match(startup.p2p, /^127\.0\.0\.1:\d+$/);
  assert.equal(startup.websocket, `ws://${startup.http}/`);
  socket = new WebSocket(startup.websocket);
  await deadline(once(socket, 'open'));
  let nextId = 0;
  async function rpc(method, params) {
    const id = ++nextId;
    const pending = once(socket, 'message');
    socket.send(JSON.stringify({ jsonrpc: '2.0', id, method, params }));
    const [event] = await deadline(pending);
    const result = JSON.parse(event.data);
    assert.equal(result.id, id);
    return result;
  }
  assert.equal((await rpc('eth_chainId', [])).result, '0x2e1c4');
  const subscription = (await rpc('eth_subscribe', ['newHeads'])).result;
  assert.match(subscription, /^0x[0-9a-f]{32}$/);
  assert.equal((await rpc('eth_subscribe', ['logs'])).error.code, -32005);
  assert.equal((await rpc('eth_unsubscribe', [subscription])).result, true);
  assert.equal((await rpc('eth_unsubscribe', [subscription])).result, false);
  assert.match((await rpc('eth_subscribe', ['newPendingTransactions'])).result, /^0x/);
  const status = await deadline(new Promise((accept, reject) => {
    const request = http.request(`http://${startup.http}/`, { headers: { Connection: 'Upgrade', Upgrade: 'websocket',
      'Sec-WebSocket-Key': randomBytes(16).toString('base64'), 'Sec-WebSocket-Version': '13' } }, response => {
      response.resume(); accept(response.statusCode);
    });
    request.on('upgrade', (_response, upgraded) => { upgraded.destroy(); reject(new Error('connection limit was not applied')); });
    request.on('error', reject);
    request.end();
  }));
  assert.equal(status, 429);
  report = { format: 'QTSOS_WEBSOCKET_CLI_SMOKE_V1', state: 'complete', localChainId: 188868,
    productionChainConnected: false, nativeNodeWebSocket: true, passedChecks: 7,
    checks: ['ordinary_rpc', 'subscription_id', 'cli_subscription_limit', 'unsubscribe',
      'unknown_unsubscribe', 'resubscribe', 'cli_connection_limit'], servicesStopped: true };
} finally {
  if (child && child.exitCode === null && child.signalCode === null) {
    const exit = once(child, 'exit');
    child.kill('SIGINT');
    try { await deadline(exit, 5000); }
    catch { child.kill('SIGKILL'); await deadline(exit, 5000); }
  }
  socket?.close();
  await rm(root, { recursive: true, force: true });
}
assert.equal(child.exitCode, 0, stderr);
process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
