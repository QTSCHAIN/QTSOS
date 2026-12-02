#!/usr/bin/env python3
"""Offline genesis replay against a pinned local Besu. No external endpoints accepted."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import subprocess
import time
import urllib.request


def digest(path):
    value = hashlib.sha256()
    with open(path, 'rb') as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b''):
            value.update(chunk)
    return value.hexdigest()


def rpc(port, method, params=None):
    body = json.dumps({'jsonrpc': '2.0', 'id': 1, 'method': method, 'params': params or []}).encode()
    request = urllib.request.Request('http://127.0.0.1:%d' % port, body, {'Content-Type': 'application/json'})
    with urllib.request.urlopen(request, timeout=45) as response:
        result = json.load(response)
    if 'error' in result:
        raise RuntimeError((method, result['error']))
    return result['result']


class Run:
    def __init__(self, args):
        self.args = args
        self.root = args.root.resolve()
        self.env = dict(os.environ, JAVA_HOME=str(args.java_home.resolve()), JAVA_OPTS='-Xmx1536m')
        self.children = []

    def command(self, argv, log, expected=True):
        with open(log, 'wb') as output:
            value = subprocess.run([str(v) for v in argv], stdout=output, stderr=subprocess.STDOUT,
                                   env=self.env, timeout=1200)
        if expected and value.returncode:
            raise RuntimeError((argv, value.returncode, str(log), Path(log).read_text()[-3000:]))
        return value.returncode

    def besu(self, profile, database):
        return [self.args.besu_bin.resolve(), '--data-path=' + str(database),
                '--genesis-file=' + str(profile / 'genesis.json'), '--network-id=188868',
                '--data-storage-format=BONSAI', '--sync-mode=FULL', '--discovery-enabled=false',
                '--bootnodes=', '--nat-method=NONE', '--p2p-host=127.0.0.1',
                '--p2p-interface=127.0.0.1', '--max-peers=0', '--logging=INFO']

    def spawn(self, argv, log):
        output = open(log, 'wb')
        process = subprocess.Popen([str(v) for v in argv], stdout=output, stderr=subprocess.STDOUT,
                                   env=self.env, start_new_session=True)
        self.children.append((process, output))
        return process

    def ready(self, process, port):
        deadline = time.monotonic() + 90
        while time.monotonic() < deadline:
            if process.poll() is not None:
                raise RuntimeError(('RPC process exited', process.pid, process.returncode))
            try:
                return rpc(port, 'eth_blockNumber')
            except (OSError, ValueError):
                time.sleep(.2)
        raise TimeoutError('local RPC startup')

    def stop(self):
        for process, output in reversed(self.children):
            if process.poll() is None:
                process.send_signal(signal.SIGTERM)
                try:
                    process.wait(timeout=25)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=10)
            output.close()

    def profile(self, profile, ordinal):
        fixture = json.loads((profile / 'expected.json').read_text())
        source = profile / 'history.rlp'
        original = digest(source)
        database = profile / 'besu'
        exported = profile / 'besu-history.rlp'
        reused = getattr(self.args, 'reuse_besu_reference', False) and exported.is_file()
        if reused:
            assert database.is_dir(), 'missing matching local reference database'
            print('Reusing previously imported Besu reference %s (new QTSOS database required)' % profile.name, flush=True)
        else:
            print('Importing local Besu profile %s through #%d' % (profile.name, fixture['headNumber']), flush=True)
            self.command(self.besu(profile, database) + ['blocks', 'import', '--from=' + str(source)], profile / 'besu-import.log')
            self.command(self.besu(profile, database) + ['blocks', 'export', '--start-block=0',
                         '--end-block=%d' % (fixture['headNumber'] + 1), '--to=' + str(exported)], profile / 'besu-export.log')
        assert digest(exported) == original, 'Besu canonical export differs from supplied history'
        replay = profile / 'reexecuted'
        self.command([self.args.qtsos.resolve(), 'replay', '--genesis', profile / 'genesis.json',
                      '--blocks', exported, '--chain-dir', replay, '--expected-head-number', fixture['headNumber'],
                      '--expected-head-hash', fixture['headHash']], profile / 'replay.json')
        report = json.loads((profile / 'replay.json').read_text())
        assert report['reexecutedHistory'] and report['head']['hash'] == fixture['headHash']
        assert report['sourceSha256'] == original
        besu_port = self.args.rpc_base + ordinal * 2
        qtsos_port = besu_port + 1
        besu = self.spawn(self.besu(profile, database) + [
            '--node-private-key-file=' + str(self.root / 'reader.key'), '--p2p-port=%d' % (self.args.p2p_base + ordinal),
            '--rpc-http-enabled', '--rpc-http-host=127.0.0.1', '--rpc-http-port=%d' % besu_port,
            '--rpc-http-api=ETH,NET,WEB3,QBFT,DEBUG'], profile / 'besu-rpc.log')
        qtsos = self.spawn([self.args.qtsos.resolve(), 'run', '--genesis', profile / 'genesis.json',
            '--chain-dir', replay, '--network-id', '188868', '--node-dir', profile / 'network',
            '--p2p-listen', '127.0.0.1:%d' % (self.args.p2p_base + 10 + ordinal),
            '--http-listen', '127.0.0.1:%d' % qtsos_port], profile / 'qtsos-rpc.log')
        assert self.ready(besu, besu_port) == hex(fixture['headNumber'])
        assert self.ready(qtsos, qtsos_port) == hex(fixture['headNumber'])
        for port in (besu_port, qtsos_port):
            assert rpc(port, 'eth_chainId') == hex(188868)
            assert rpc(port, 'net_peerCount') == '0x0'
            assert rpc(port, 'eth_getBlockByNumber', ['0x0', False])['hash'] == report['genesisHash']
            assert rpc(port, 'eth_getBlockByNumber', ['latest', False])['hash'] == fixture['headHash']
        receipts = 0
        # Every canonical byte was compared above, including all 30000+ header roots and bodies.
        # Here compare independently executed receipts and externally visible final assets.
        for item in fixture['transactions']:
            pair = [rpc(port, 'eth_getTransactionReceipt', [item['hash']]) for port in (besu_port, qtsos_port)]
            assert all(pair), ('missing receipt', item)
            for key in ('transactionHash', 'transactionIndex', 'blockHash', 'blockNumber', 'from', 'to',
                        'contractAddress', 'cumulativeGasUsed', 'gasUsed', 'status', 'logsBloom', 'logs', 'effectiveGasPrice', 'type'):
                assert pair[0][key] == pair[1][key], (item['name'], key, pair)
            assert pair[0]['status'] == item['status'], (item, pair[0])
            if 'codeBytes' in item:
                for port in (besu_port, qtsos_port):
                    code = rpc(port, 'eth_getCode', [item['address'], 'latest'])
                    assert (len(code) - 2) // 2 == item['codeBytes'], (item, code[:100])
            receipts += 1
        for address in fixture['accounts']:
            for method, params in (('eth_getBalance', [address, 'latest']),
                                   ('eth_getTransactionCount', [address, 'latest']),
                                   ('eth_getCode', [address, 'latest']),
                                   ('eth_getStorageAt', [address, '0x0', 'latest'])):
                assert rpc(besu_port, method, params) == rpc(qtsos_port, method, params), (address, method)
        boundary = []
        for height in fixture['validatorCheckpoints']:
            values = [rpc(port, 'qbft_getValidatorsByBlockNumber', [hex(height)]) for port in (besu_port, qtsos_port)]
            assert sorted(values[0]) == sorted(values[1]), ('validators', height, values)
            boundary.append({'number': height, 'validators': values[0]})
        assert digest(source) == original
        result = {'name': profile.name, 'historySha256': original, 'besuVersion': rpc(besu_port, 'web3_clientVersion'),
                  'besuReferenceReused': reused,
                  'replay': report, 'identicalCanonicalBlocks': fixture['headNumber'] + 1,
                  'matchingReceipts': receipts, 'validatorCheckpoints': boundary, 'cases': fixture['cases']}
        self.stop()
        return result

    def negatives(self, profile):
        values = []
        for case in json.loads((profile / 'invalid.json').read_text()):
            output = profile / ('invalid-' + case['name'])
            code = self.command([self.args.qtsos.resolve(), 'replay', '--genesis', profile / 'genesis.json',
                '--blocks', profile / case['file'], '--chain-dir', output,
                '--expected-head-number', case['headNumber'], '--expected-head-hash', case['headHash']],
                profile / (case['name'] + '-qtsos.log'), expected=False)
            assert code != 0 and not output.exists(), ('QTSOS accepted invalid history', case)
            database = profile / ('invalid-besu-' + case['name'])
            code = self.command(self.besu(profile, database) + ['blocks', 'import', '--from=' + str(profile / case['file'])],
                                profile / (case['name'] + '-besu.log'), expected=False)
            assert code != 0, ('Besu accepted invalid history', case)
            reference_log = (profile / (case['name'] + '-besu.log')).read_text()
            assert 'invalid block' in reference_log.lower(), ('Besu failed before block validation', case, reference_log[-2000:])
            qtsos_log = (profile / (case['name'] + '-qtsos.log')).read_text()
            assert 'offline replay rejected block #1' in qtsos_log, ('QTSOS failed before block validation', case, qtsos_log)
            values.append({'name': case['name'], 'qtsosRejected': True, 'besuRejected': True})
            # Invalid databases are disposable local fixtures, remove only this run's directory.
            import shutil
            shutil.rmtree(database)
        return values


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('qtsos', 'generator', 'besu-bin', 'java-home', 'root', 'report'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--rpc-base', type=int, default=18950)
    parser.add_argument('--p2p-base', type=int, default=31750)
    parser.add_argument('--reuse-besu-reference', action='store_true',
                        help='Reuse this trusted local run\'s exported reference; QTSOS output must still be absent.')
    args = parser.parse_args()
    if args.root.exists() and not args.reuse_besu_reference:
        raise SystemExit('root must be new; refusing to reuse data')
    if not args.reuse_besu_reference:
        args.root.mkdir(parents=True)
    elif not args.root.is_dir():
        raise SystemExit('reference root is missing')
    run = Run(args)
    result = {'scope': 'local-only, original London/QBFT rules; public fixture keys',
              'qtsosSha256': digest(args.qtsos), 'generatorSha256': digest(args.generator),
              'besuAppSha256': digest(args.besu_bin.resolve().parent.parent / 'lib' / 'besu-app-26.2.0.jar'),
              'harnessSha256': digest(Path(__file__)),
              'profiles': [], 'passed': False}
    try:
        if not args.reuse_besu_reference:
            run.command([args.generator.resolve(), args.root.resolve()], args.root / 'generator.log')
        for i, name in enumerate(('original-rules', 'contract-limit')):
            result['profiles'].append(run.profile(args.root / name, i))
        result['invalidHistories'] = run.negatives(args.root / 'original-rules')
        result['passed'] = True
    finally:
        run.stop()
        result['ownedProcessesExited'] = all(p.poll() is not None for p, _ in run.children)
        result['processes'] = [{'pid': p.pid, 'exitCode': p.returncode} for p, _ in run.children]
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps(result, indent=2) + '\n')
    print(json.dumps({'passed': True, 'report': str(args.report)}, indent=2), flush=True)


if __name__ == '__main__':
    main()
