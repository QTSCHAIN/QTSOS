#!/usr/bin/env python3
"""Reopen completed local large-message databases without validators or external peers."""
import argparse
import json
import os
from pathlib import Path
import signal
import subprocess
import time
import urllib.request


def rpc(port, method, params=None):
    request = urllib.request.Request('http://127.0.0.1:%d' % port,
        json.dumps({'jsonrpc': '2.0', 'id': 1, 'method': method, 'params': params or []}).encode(),
        {'Content-Type': 'application/json'})
    with urllib.request.urlopen(request, timeout=10) as response:
        result = json.load(response)
    assert 'error' not in result, result
    return result['result']


def verify(root, name, besu, java):
    report = json.loads((root / (name + '-report.json')).read_text())
    assert report['state'] == 'passed' and report['chainId'] == 188868
    case = next(c for c in report['cases'] if c['name'] == 'seven-node-native-sync-and-differential')
    height = case['evidence']['matchingFinalAssetStateAt']
    work = Path(report['workDirectory'])
    fixtures = work.parent
    genesis = fixtures / 'genesis.json'
    assert json.loads(genesis.read_text())['config']['chainId'] == 188868
    public = json.loads((fixtures / 'public.json').read_text())
    processes, logs = [], []
    try:
        for i in [0, 1, 2, 5, 6]:
            data = work / ('node-%d' % i)
            if i in [0, 1, 5]:
                command = [root / 'qtsos-under-test', 'run', '--genesis', genesis,
                    '--chain-dir', data / 'chain', '--node-dir', fixtures / ('frozen-reader-%d' % i),
                    '--network-id', '188868', '--p2p-listen', '127.0.0.1:%d' % (32400 + i),
                    '--http-listen', '127.0.0.1:%d' % (19400 + i)]
                environment = os.environ.copy()
            else:
                # Candidate key is not in the validator set; P2P is also disabled.
                command = [besu, '--data-path=' + str(data), '--genesis-file=' + str(genesis),
                    '--node-private-key-file=' + str(fixtures / 'validator-5.key'),
                    '--network-id=188868', '--p2p-enabled=false', '--discovery-enabled=false',
                    '--bootnodes=', '--nat-method=NONE', '--sync-mode=FULL',
                    '--rpc-http-enabled', '--rpc-http-host=127.0.0.1',
                    '--rpc-http-port=%d' % (19400 + i), '--rpc-http-api=ETH,NET,WEB3']
                environment = dict(os.environ, JAVA_HOME=str(java), JAVA_OPTS='-Xmx512m')
            output = open(fixtures / ('frozen-reader-%d.log' % i), 'wb')
            logs.append(output)
            processes.append(subprocess.Popen(list(map(str, command)), stdout=output,
                stderr=subprocess.STDOUT, env=environment, start_new_session=True))
        deadline = time.monotonic() + 90
        for i, process in zip([0, 1, 2, 5, 6], processes):
            while True:
                assert process.poll() is None, ('frozen reader exited', i)
                try:
                    assert rpc(19400 + i, 'eth_chainId') == hex(188868)
                    break
                except OSError:
                    assert time.monotonic() < deadline
                    time.sleep(.1)
        indexes = [0, 1, 2, 5, 6]
        before = [rpc(19400 + i, 'eth_blockNumber') for i in indexes]
        assert before == [hex(height)] * 5, ('persisted heads differ', name, before, height)
        heads = [rpc(19400 + i, 'eth_getBlockByNumber', ['latest', False]) for i in indexes]
        for other in heads[1:]:
            assert (other['hash'], other['stateRoot']) == (heads[0]['hash'], heads[0]['stateRoot'])
        values = {}
        for address in [public['validators'][0]['address'], '0x' + '99' * 20,
                        '0x0000000000000000000000000000000000001000']:
            values[address] = {}
            for method in ['eth_getBalance', 'eth_getTransactionCount', 'eth_getCode']:
                actual = [rpc(19400 + i, method, [address, 'latest']) for i in indexes]
                assert all(v == actual[0] for v in actual), (address, method, actual)
                values[address][method] = actual[0]
        after = [rpc(19400 + i, 'eth_blockNumber') for i in indexes]
        assert after == before
        assert [rpc(19400 + i, 'net_peerCount') for i in indexes] == ['0x0'] * 5
        return {'profile': name, 'height': height, 'hash': heads[0]['hash'], 'stateRoot': heads[0]['stateRoot'],
                'headsBefore': before, 'headsAfter': after, 'allPeersZero': True, 'assets': values,
                'ownedPids': [p.pid for p in processes]}
    finally:
        for process in reversed(processes):
            if process.poll() is None:
                process.send_signal(signal.SIGTERM)
                try:
                    process.wait(timeout=20)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=10)
        for output in logs:
            output.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ['run-root', 'besu-bin', 'java-home', 'report']:
        parser.add_argument('--' + name, type=Path, required=True)
    args = parser.parse_args()
    result = [verify(args.run_root.resolve(), name, args.besu_bin.resolve(), args.java_home.resolve())
              for name in ['default', 'aligned']]
    args.report.write_text(json.dumps({'passed': True, 'profiles': result, 'ownedProcessesStopped': True}, indent=2) + '\n')
    print(json.dumps({'passed': True, 'heights': [p['height'] for p in result]}))


if __name__ == '__main__':
    main()
