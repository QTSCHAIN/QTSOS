#!/usr/bin/env python3
"""Local 5-Besu -> 5-QTSOS takeover, rollback and durable-pool acceptance.

Only chain 188868, fixed public fixture keys and loopback listeners/peers are
accepted. No production configuration, data directory or key is used.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import threading
import tempfile
import time
import urllib.request
import urllib.error

from active_shieldbft import Test


class Takeover(Test):
    def __init__(self, args):
        super().__init__(args)
        self.opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        self.kinds = {}
        self.timeline = []
        self.verified = 0
        self.block_digest = hashlib.sha256()
        self.workload = []
        self.worker_error = None
        self.worker = None
        self.stop_work = threading.Event()
        self.pause_work = threading.Event()
        self.paused = threading.Event()
        self.contract = None
        self.peer_groups = None
        self.signer_root = None
        self.signer_epochs = []
        self.diagnostic_snapshots = []
        self.preflights = []
        fixture_keys = [(self.root / ('validator-%d.key' % i)).read_text().strip() for i in range(6)]
        if set(fixture_keys[:5]) != {('%02x' % i) * 32 for i in range(1, 6)} or fixture_keys[5] != '06' * 32:
            raise ValueError('only fixed PUBLIC test keys are accepted')
        for index in range(6):
            address = self.cli(['wallet', 'address', '--keystore', self.root / ('validator-%d.json' % index),
                                '--password-file', self.root / 'password'])
            if address['address'].lower() != self.public['validators'][index]['address'].lower():
                raise ValueError('fixture keystore identity mismatch')
        for base in (args.rpc_base, args.p2p_base):
            if not 1024 <= base <= 65520:
                raise ValueError('invalid local port range')
        ports = [base + i for base in (args.rpc_base, args.p2p_base) for i in range(15)]
        if len(set(ports)) != len(ports):
            raise ValueError('overlapping port ranges')
        for port in ports:
            with socket.socket() as probe:
                probe.bind(('127.0.0.1', port))
        self.report.update(format='QTSOS_LOCAL_TAKEOVER_V1', topology='5 Besu -> 5 QTSOS, same five validator identities',
                           binarySha256=hashlib.sha256(args.binary.read_bytes()).hexdigest(),
                           harnessSha256=hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
                           rpcBase=args.rpc_base, p2pBase=args.p2p_base,
                           loopbackOnly=True, discoveryEnabled=False, networkId=188868,
                           transitions=self.timeline, workload=self.workload)
        self.report['independentSigners'] = args.independent_signers
        self.report['signerEpochEvents'] = self.signer_epochs
        self.report['diagnosticSnapshots'] = self.diagnostic_snapshots
        self.report['preflightChecks'] = self.preflights
        self.save()

    def url(self, index):
        return 'http://127.0.0.1:%d' % (self.args.rpc_base + index)

    def enode(self, index):
        return 'enode://' + self.public['validators'][index]['publicKey'] + '@127.0.0.1:%d' % (self.args.p2p_base + index)

    def rpc(self, index, method, params=None):
        request = urllib.request.Request(self.url(index),
            data=json.dumps({'jsonrpc': '2.0', 'id': 1, 'method': method, 'params': params or []}).encode(),
            headers={'Content-Type': 'application/json'})
        with self.opener.open(request, timeout=5) as response:
            body = json.load(response)
        if 'error' in body:
            raise AssertionError((index, method, body['error']))
        return body['result']

    def get(self, index, path):
        try:
            response = self.opener.open(self.url(index) + path, timeout=5)
        except urllib.error.HTTPError as error:
            response = error
        with response:
            raw = response.read(1024 * 1024 + 1)
            assert len(raw) <= 1024 * 1024, 'diagnostic response too large'
            return response.code, raw.decode()

    def diagnostics(self, index, validator_ready=True):
        last = {}
        def sample():
            code, raw = self.get(index, '/health/live')
            assert code == 200 and json.loads(raw)['live'] is True
            code, raw = self.get(index, '/health/ready')
            health = json.loads(raw)
            last.clear()
            last.update(health)
            if not health.get('assessmentComplete') or health['validator']['ready'] != validator_ready:
                return False
            assert health['rpc']['ready'] is True, health
            assert code == (200 if validator_ready else 503), health
            if not validator_ready:
                assert 'quorum_not_connected' in health['validator']['reasons'], health
            status, text = self.get(index, '/metrics')
            assert status == 200
            metrics = {}
            names = ['qtsos_head_number', 'qtsos_imported_blocks_total', 'qtsos_admitted_transactions_total',
                     'qtsos_rpc_requests_total', 'qtsos_ws_connections', 'qtsos_ws_subscriptions',
                     'qtsos_validator_ready', 'qtsos_rpc_slots_in_use']
            for line in text.splitlines():
                if line and not line.startswith('#'):
                    name, value = line.rsplit(' ', 1)
                    if name in names:
                        metrics[name] = float(value)
            assert set(metrics) == set(names), (index, metrics)
            assert metrics['qtsos_head_number'] >= health['headNumber']
            if not validator_ready:
                assert metrics['qtsos_validator_ready'] == 0
            return {'node': index, 'pid': self.processes[index].pid, 'rpcReady': health['rpc']['ready'],
                    'syncReady': health['sync']['ready'], 'validatorReady': health['validator']['ready'],
                    'headNumber': health['headNumber'], 'connectedValidators': health['connectedValidatorCount'],
                    'quorum': health['quorum'], 'signerEpoch': health['validator']['consensus']['signerEpoch'],
                    'validatorReasons': health['validator']['reasons'], 'metrics': metrics}
        try:
            value = self.until(sample, timeout=40)
        except AssertionError as error:
            raise AssertionError(('diagnostic readiness failed', index, validator_ready, last)) from error
        self.diagnostic_snapshots.append(value)
        return value

    def preflight(self, index, reference, checkpoint, validator, phase):
        command = ['doctor', '--rpc', self.url(index), '--reference-rpc', self.url(reference),
                   '--genesis', self.root / 'genesis.json', '--network-id', 188868,
                   '--validator', validator, '--phase', phase, '--checkpoint', checkpoint]
        if phase == 'validator' and self.args.independent_signers:
            command += ['--require-independent-signer']
        last = {}
        def attempt():
            output = subprocess.run([str(self.args.binary.resolve())] + list(map(str, command)),
                                    capture_output=True, text=True, timeout=20)
            last.clear()
            last.update(json.loads(output.stdout) if output.stdout else {'error': output.stderr})
            return dict(last) if output.returncode == 0 else False
        try:
            report = self.until(attempt, timeout=45)
        except AssertionError as error:
            raise AssertionError(('preflight failed', index, phase, last)) from error
        assert report['eligible'] is True and report['checkpointMatch'] is True
        assert report['oldInstanceExclusivity'] == 'external'
        evidence = {'node': index, 'phase': phase, 'referenceNode': reference, 'checkpoint': checkpoint,
                    'validator': validator, 'report': report}
        self.preflights.append(evidence)
        if phase == 'warmup':
            bad = dict(report['expected'])
            bad['checkpoint'] = dict(bad['checkpoint'], hash='0x' + '00' * 32)
            refused = self.rpc(index, 'qtsos_preflight', [bad])
            assert refused['eligible'] is False and 'checkpoint_mismatch' in refused['reasons']
            evidence['wrongCheckpointRefused'] = True
        return evidence

    def start(self, index, qtsos, warmup=False):
        slot = index + 10 if warmup else index
        if slot in self.processes:
            raise RuntimeError('previous process must exit before replacement')
        directory = self.work / (('qtsos-' if qtsos else 'besu-') + str(index))
        directory.mkdir(exist_ok=True)
        if qtsos:
            command = [str(self.args.binary.resolve()), 'run', '--genesis', str(self.root / 'genesis.json'),
                       '--chain-dir', str(directory / 'chain'), '--node-dir', str(directory / 'network'),
                       '--network-id', '188868', '--p2p-listen', '127.0.0.1:%d' % (self.args.p2p_base + slot),
                       '--http-listen', '127.0.0.1:%d' % (self.args.rpc_base + slot)]
            if not warmup:
                if self.args.independent_signers:
                    credential = self.grant_signer(index)
                    command += ['--validator-signer-socket', str(self.signer_socket(index)),
                                '--validator-signer-credentials', str(credential), '--qbft-vote-rpc']
                else:
                    command += ['--validator-keystore', str(self.root / ('validator-%d.json' % index)),
                                '--validator-password-file', str(self.root / 'password'), '--qbft-vote-rpc']
            peers = self.peer_groups[index] if self.peer_groups else range(5)
            for peer in peers:
                if peer != index:
                    command += ['--peer', self.enode(peer)]
            environment = os.environ.copy()
        else:
            if not warmup and index < 5 and self.args.independent_signers and self.kinds.get(index) == 'QTSOS':
                self.grant_signer(index, 'parked-for-besu')
            # The sixth public key is NOT a genesis validator; it is used only
            # by the pre-sync process and the final independent Besu reader.
            key_index = 5 if warmup else index
            (directory / 'static-nodes.json').write_text(json.dumps([self.enode(i) for i in range(5) if i != index]) + '\n')
            command = [str(self.args.besu_bin.resolve()), '--data-path=' + str(directory),
                       '--genesis-file=' + str(self.root / 'genesis.json'),
                       '--node-private-key-file=' + str(self.root / ('validator-%d.key' % key_index)),
                       '--network-id=188868', '--sync-mode=FULL', '--discovery-enabled=false', '--bootnodes=', '--nat-method=NONE',
                       '--p2p-host=127.0.0.1', '--p2p-interface=127.0.0.1',
                       '--p2p-port=%d' % (self.args.p2p_base + slot),
                       '--rpc-http-enabled', '--rpc-http-host=127.0.0.1', '--rpc-http-port=%d' % (self.args.rpc_base + slot),
                       '--rpc-http-api=ETH,NET,WEB3,ADMIN,QBFT,DEBUG', '--min-gas-price=0',
                       '--data-storage-format=BONSAI']
            environment = dict(os.environ, JAVA_HOME=str(self.args.java_home.resolve()), JAVA_OPTS='-Xmx512m')
        log = open(directory / ('warmup.log' if warmup else 'validator.log'), 'ab')
        self.logs.append(log)
        process = subprocess.Popen(command, stdout=log, stderr=subprocess.STDOUT, env=environment, start_new_session=True)
        self.processes[slot] = process
        if not warmup and index < 5:
            self.kinds[index] = 'QTSOS' if qtsos else 'Besu'
        return process.pid

    def stop(self, index, crash=False):
        process = self.processes.get(index)
        if process is None:
            return
        if process.poll() is None:
            process.send_signal(signal.SIGKILL if crash else signal.SIGTERM)
            try:
                process.wait(timeout=20)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=10)
        if process.poll() is None:
            raise RuntimeError('child did not exit')
        self.processes.pop(index)
        self.report.setdefault('processExits', []).append({'slot': index, 'pid': process.pid,
                                                         'returnCode': process.returncode, 'crashInjected': crash})

    def ready(self, index):
        self.until(lambda: self.rpc(index, 'eth_chainId') == hex(188868), timeout=90)

    def verify_range(self, start, end, indexes):
        receipts = 0
        for height in range(start, end + 1):
            evidence = self.compare_block(height, indexes)
            block = self.rpc(indexes[0], 'eth_getBlockByNumber', [hex(height), False])
            for tx_hash in block['transactions']:
                values = [self.rpc(i, 'eth_getTransactionReceipt', [tx_hash]) for i in indexes]
                assert all(values), (height, tx_hash, 'missing receipt')
                fields = ('blockHash', 'blockNumber', 'transactionHash', 'transactionIndex', 'from', 'to',
                          'gasUsed', 'cumulativeGasUsed', 'status', 'effectiveGasPrice', 'contractAddress', 'logs', 'logsBloom')
                for other in values[1:]:
                    for field in fields:
                        assert values[0][field] == other[field], (height, tx_hash, field)
                receipts += 1
            if start == self.verified + 1:
                self.block_digest.update(json.dumps({'height': height, **evidence}, sort_keys=True).encode())
        return receipts

    def checkpoint(self):
        if self.worker:
            self.pause_work.set()
            self.until(lambda: self.paused.is_set() or self.worker_error, timeout=40)
            assert self.worker_error is None, self.worker_error
        try:
            target = min(self.heads())
            self.common(target)
            expected_validators = {v['address'].lower() for v in self.public['validators'][:5]}
            for index in range(5):
                validators = self.rpc(index, 'qbft_getValidatorsByBlockNumber', ['pending'])
                assert {v.lower() for v in validators} == expected_validators
            receipts = self.verify_range(self.verified + 1, target, list(range(5)))
            self.verified = target
            # With workload paused, no rewards and no outstanding transactions,
            # empty blocks cannot change these account/contract values.
            accounts = [v['address'] for v in self.public['validators']] + ['0x' + '00' * 19 + '50']
            state = {}
            for address in accounts:
                balances = [self.rpc(i, 'eth_getBalance', [address, 'latest']) for i in range(5)]
                nonces = [self.rpc(i, 'eth_getTransactionCount', [address, 'latest']) for i in range(5)]
                assert len(set(balances)) == len(set(nonces)) == 1, address
                state[address] = {'balance': balances[0], 'nonce': nonces[0]}
            if self.contract:
                for method, params in [('eth_getCode', [self.contract, 'latest']),
                                       ('eth_getStorageAt', [self.contract, '0x0', 'latest'])]:
                    values = [self.rpc(i, method, params) for i in range(5)]
                    assert len(set(values)) == 1, method
                    state[method] = values[0]
            observations = [self.diagnostics(i) for i in range(5) if self.kinds[i] == 'QTSOS']
            return {'diagnostics': observations, 'verifiedThrough': target, 'matchingReceiptsInRange': receipts,
                    'blockDigestSha256': self.block_digest.hexdigest(), 'accountsAndContract': state,
                    'unchangedValidators': sorted(expected_validators),
                    'clients': dict(self.kinds), 'block': self.compare_block(target)}
        finally:
            self.pause_work.clear()

    def bootstrap(self):
        if self.args.independent_signers:
            self.start_signers()
        for index in range(5):
            self.start(index, False)
        for index in range(5):
            self.ready(index)
            self.until(lambda i=index: 'besu/v26.2.0/' in self.rpc(i, 'web3_clientVersion').lower())
        self.common(6)
        self.report['genesisHash'] = self.rpc(0, 'eth_getBlockByNumber', ['0x0', False])['hash']
        return self.checkpoint()

    def signed(self, nonce, queued=False, replacement=False):
        tx = {'chainId': 188868, 'nonce': nonce, 'gas': 21000, 'gasPrice': 2_000_000_000,
              'to': '0x' + '00' * 19 + '50', 'value': nonce + 1}
        kind = nonce % 5
        if not queued and kind == 1:
            tx.update(type=1, accessList=[])
        elif not queued and kind == 2:
            tx.pop('gasPrice')
            tx.update(type=2, maxFeePerGas=3_000_000_000, maxPriorityFeePerGas=1_000_000_000)
        elif not queued and kind in (3, 4):
            tx.update(to=self.contract if kind == 3 else '0x' + '00' * 19 + '61', value=0, gas=100000,
                      data='0x' + ('%064x' % nonce) if kind == 3 else '0x')
        if replacement:
            tx['gasPrice'] = 2_400_000_000
        tag = '%d-%s-%d' % (nonce, 'replacement' if replacement else 'tx', time.time_ns())
        transaction = self.work / (tag + '.json')
        output = self.work / (tag + '.signed.json')
        transaction.write_text(json.dumps(tx))
        result = self.cli(['tx', 'sign', '--keystore', self.root / 'validator-5.json',
                           '--password-file', self.root / 'password', '--transaction', transaction, '--out', output])
        return result, ('0x0' if not queued and kind == 4 else '0x1')

    def workload_loop(self):
        try:
            nonce = 0
            while not self.stop_work.is_set():
                if self.pause_work.is_set():
                    self.paused.set()
                    self.stop_work.wait(0.05)
                    continue
                self.paused.clear()
                signed, expected = self.signed(nonce)
                tx_hash = signed['hash']
                accepted = False
                deadline = time.monotonic() + 60
                receipt = None
                while time.monotonic() < deadline:
                    for index in range(5):
                        if index not in self.processes:
                            continue
                        try:
                            if not accepted:
                                assert self.rpc(index, 'eth_sendRawTransaction', [signed['raw']]) == tx_hash
                                accepted = True
                            receipt = self.rpc(index, 'eth_getTransactionReceipt', [tx_hash])
                            if receipt:
                                break
                        except (OSError, AssertionError):
                            continue
                    if receipt:
                        break
                    time.sleep(0.1)
                assert receipt and receipt['status'] == expected, ('workload receipt', nonce, receipt)
                self.workload.append({'hash': tx_hash, 'nonce': nonce, 'block': receipt['blockNumber'], 'status': expected})
                nonce += 1
                self.stop_work.wait(0.3)
        except Exception as error:
            self.worker_error = str(error)
            self.paused.set()

    def migrate(self, index, qtsos=True):
        previous = self.kinds[index]
        pid = self.start(index, qtsos, warmup=True)
        warm = index + 10
        self.ready(warm)
        if qtsos:
            assert self.rpc(warm, 'qtsos_status')['validatorSigning'] is False
        initial = min(self.heads())
        self.common(initial, [warm])
        old_pid = self.processes[index].pid
        self.stop(index)
        remaining = [i for i in range(5) if i != index]
        # Let honest remaining validators finalize past the stopped instance's
        # in-flight height before the replacement identity may sign anything.
        barrier = max(self.heads(remaining)) + 2
        self.common(barrier, remaining + [warm])
        anchor = self.compare_block(barrier, remaining + [warm])
        warmup_preflight = self.preflight(warm, remaining[0], barrier,
            self.public['validators'][index]['address'], 'warmup') if qtsos else None
        self.stop(warm)
        self.start(index, qtsos)
        self.ready(index)
        target = max(self.heads(remaining)) + 10
        self.common(target)
        contributed = None
        active_preflight = None
        if qtsos:
            active_preflight = self.preflight(index, remaining[0], barrier,
                self.public['validators'][index]['address'], 'validator')
            if self.args.independent_signers:
                status = self.rpc(index, 'qtsos_status')
                assert status['consensus']['signingJournal'] == 'independent_signer_anchored_wal'
                assert not (self.work / ('qtsos-%d' % index) / 'network/qbft-journal').exists()
                identity_file = self.work / ('qtsos-%d' % index) / 'network/p2p-key'
                if identity_file.exists():
                    assert identity_file.read_text().strip() != (self.root / ('validator-%d.key' % index)).read_text().strip()
            address = self.public['validators'][index]['address'].lower()
            proofs = [self.rpc(index, 'qtsos_getBlockSigners', [hex(h)]) for h in range(barrier + 1, target + 1)]
            assert all(len(set(p['commitSigners'])) >= 4 for p in proofs)
            assert any(address in [a.lower() for a in p['commitSigners']] for p in proofs)
            proposers = [self.rpc(index, 'eth_getBlockByNumber', [hex(h), False])['miner'].lower()
                         for h in range(barrier + 1, target + 1)]
            assert address in proposers, 'replacement did not propose a committed block'
            contributed = {'commitSigner': address, 'proposedBlock': True}
        transition = {'index': index, 'from': previous, 'to': self.kinds[index], 'oldPid': old_pid,
                      'warmupPid': pid, 'oldExitedBeforeNewSigner': True, 'handoverBarrier': barrier,
                      'barrierBlock': anchor, 'validatorIdentity': self.public['validators'][index]['address'],
                      'warmupPreflight': warmup_preflight, 'validatorPreflight': active_preflight,
                      'contribution': contributed, 'checkpoint': self.checkpoint()}
        self.timeline.append(transition)
        return transition

    def signer_socket(self, index):
        return self.signer_root / ('s%d/control.sock' % index)

    def signer_paths(self, index):
        return ['--genesis', self.root / 'genesis.json', '--signer-dir', self.signer_root / ('s%d' % index),
                '--anchor-dir', self.signer_root / ('a%d' % index)]

    def signer_admin(self, index, op, extra=()):
        return self.cli(['signer', op, '--socket', self.signer_socket(index),
                         '--admin-token-file', self.signer_root / ('admin%d' % index)] + list(extra))

    def serve_signer(self, index):
        log = open(self.signer_root / ('signer%d.log' % index), 'ab')
        self.logs.append(log)
        command = [str(self.args.binary.resolve()), 'signer', 'serve'] + list(map(str, self.signer_paths(index))) + [
            '--keystore', str(self.root / ('validator-%d.json' % index)), '--password-file', str(self.root / 'password')]
        self.processes[100 + index] = subprocess.Popen(command, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        self.until(lambda: self.signer_admin(index, 'status'), timeout=30)

    def start_signers(self):
        self.signer_root = Path(tempfile.mkdtemp(prefix='qsa-', dir='/private/tmp' if Path('/private/tmp').exists() else '/tmp'))
        self.report['signerDirectory'] = str(self.signer_root)
        for index in range(5):
            initialized = self.cli(['signer', 'init'] + self.signer_paths(index) + [
                '--keystore', self.root / ('validator-%d.json' % index), '--password-file', self.root / 'password',
                '--admin-token-out', self.signer_root / ('admin%d' % index)])
            assert initialized['address'].lower() == self.public['validators'][index]['address'].lower()
            self.serve_signer(index)

    def grant_signer(self, index, purpose='validator'):
        status = self.signer_admin(index, 'status')
        path = self.signer_root / ('lease-%d-%d.json' % (index, status['epoch'] + 1))
        granted = self.signer_admin(index, 'handover', ['--expected-epoch', status['epoch'],
            '--instance-id', '%s-%d-%d' % (purpose, index, status['epoch'] + 1), '--credentials-out', path])
        self.signer_epochs.append({'index': index, 'epoch': granted['epoch'], 'purpose': purpose,
                                   'height': status['height'], 'round': status['round'], 'previousInstanceFenced': True})
        return path

    def signer_backup_recovery(self):
        self.stop(0)
        old = self.signer_root / 'before-handover.backup'
        self.signer_admin(0, 'backup', ['--out', old])
        self.grant_signer(0, 'offline-recovery')
        current = self.signer_root / 'current.backup'
        self.signer_admin(0, 'backup', ['--out', current])
        restore = ['signer', 'restore'] + self.signer_paths(0)
        def rejected(backup):
            result = subprocess.run([str(self.args.binary.resolve())] + list(map(str, restore + ['--backup', backup])),
                                    capture_output=True, text=True, timeout=20)
            assert result.returncode != 0, 'unsafe restore was accepted'
            return result.stderr.strip()
        online_error = rejected(current)
        self.stop(100)
        stale_error = rejected(old)
        assert 'rollback' in stale_error
        assert self.cli(restore + ['--backup', current])['restored'] is True
        self.serve_signer(0)
        self.start(0, True, warmup=True)
        self.ready(10)
        barrier = max(self.heads([1, 2, 3, 4])) + 2
        self.common(barrier, [1, 2, 3, 4, 10])
        self.stop(10)
        self.start(0, True)
        self.ready(0)
        self.common(barrier + 5)
        return {'onlineRestoreRefused': online_error, 'staleBackupRefused': stale_error,
                'currentBackupRestoredWithoutRewindingAnchor': True, 'nodeResumedAfterFreshFencingEpoch': True,
                'checkpoint': self.checkpoint()}

    def finish_workload(self):
        self.pause_work.clear()
        self.stop_work.set()
        if self.worker:
            self.worker.join(timeout=65)
            assert not self.worker.is_alive(), 'workload did not stop'
            assert self.worker_error is None, self.worker_error
            self.worker = None

    def durable_pool_faults(self):
        self.finish_workload()
        self.stop(4)
        target = max(self.heads([0, 1, 2, 3])) + 7
        self.common(target, [0, 1, 2, 3])
        assert any(self.rpc(0, 'qtsos_getBlockSigners', [hex(h)])['round'] > 0 for h in range(target - 6, target + 1))
        self.stop(3)
        time.sleep(1)
        frozen = self.heads([0, 1, 2])
        time.sleep(3)
        assert self.heads([0, 1, 2]) == frozen, 'three validators finalized without quorum'
        unavailable = [self.diagnostics(i, False) for i in [0, 1, 2]]
        sender = self.public['validators'][5]['address']
        nonce = int(self.rpc(0, 'eth_getTransactionCount', [sender, 'latest']), 16)
        pending, _ = self.signed(nonce, queued=True)
        old, _ = self.signed(nonce + 2, queued=True)
        new, _ = self.signed(nonce + 2, queued=True, replacement=True)
        for signed in (pending, old, new):
            assert self.rpc(0, 'eth_sendRawTransaction', [signed['raw']]) == signed['hash']
        status = self.rpc(0, 'txpool_status')
        assert status == {'pending': '0x1', 'queued': '0x1'}, status
        self.stop(0, crash=True)
        self.start(0, True)
        self.ready(0)
        assert self.rpc(0, 'txpool_status') == status
        for signed in (pending, new):
            value = self.rpc(0, 'eth_getTransactionByHash', [signed['hash']])
            assert value and value['blockHash'] is None
        assert self.rpc(0, 'eth_getTransactionByHash', [old['hash']]) is None
        assert self.rpc(0, 'eth_getTransactionCount', [sender, 'pending']) == hex(nonce + 1)
        self.start(3, True)
        self.ready(3)
        self.until(lambda: self.rpc(0, 'eth_getTransactionReceipt', [pending['hash']]))
        assert self.rpc(0, 'eth_getTransactionReceipt', [new['hash']]) is None
        gap, _ = self.signed(nonce + 1, queued=True)
        assert self.rpc(0, 'eth_sendRawTransaction', [gap['raw']]) == gap['hash']
        self.until(lambda: self.rpc(0, 'eth_getTransactionReceipt', [new['hash']]))
        self.start(4, True)
        self.ready(4)
        target = max(self.heads()) + 3
        self.common(target)
        for index in range(5):
            assert self.rpc(index, 'txpool_status') == {'pending': '0x0', 'queued': '0x0'}
            for signed in (pending, gap, new):
                assert self.rpc(index, 'eth_getTransactionReceipt', [signed['hash']])['status'] == '0x1'
        return {'fourOfFiveContinue': True, 'threeOfFiveStall': True, 'sigkillRecoveredPendingAndQueued': True,
                'quorumHealthObservations': unavailable, 'replacementPreserved': True, 'nonceGapFilledAndMined': True,
                'confirmedTransactionsRemoved': True, 'checkpoint': self.checkpoint()}

    def independent_reader(self):
        self.start(5, False)
        self.ready(5)
        target = min(self.heads())
        self.common(target, [5])
        receipts = self.verify_range(0, target, [0, 1, 2, 3, 4, 5])
        return {'besu26ReaderSyncedFromFiveQtsos': True, 'verifiedFromGenesisThrough': target,
                'matchingReceipts': receipts, 'version': self.rpc(5, 'web3_clientVersion'),
                'block': self.compare_block(target, [0, 1, 2, 3, 4, 5])}

    def partition_and_heal(self):
        # Restart into disconnected static-peer groups. There is no discovery,
        # and actual connected peer IDs are checked, not only configuration.
        before = self.heads()
        for index in range(5):
            self.stop(index)
        self.peer_groups = {i: ([0, 1, 2] if i < 3 else [3, 4]) for i in range(5)}
        for index in range(5):
            self.start(index, True)
        for index in range(5):
            self.ready(index)
        def topology():
            observed = {}
            for i in range(5):
                expected = {'0x' + self.public['validators'][j]['publicKey'] for j in self.peer_groups[i] if j != i}
                observed[i] = {p['id'] for p in self.rpc(i, 'qtsos_status')['peers']}
                if observed[i] != expected:
                    return False
            return {str(i): sorted(ids) for i, ids in observed.items()}
        connections = self.until(topology)
        time.sleep(1)
        frozen = self.heads()
        signed, _ = self.signed(int(self.rpc(0, 'eth_getTransactionCount',
                                [self.public['validators'][5]['address'], 'latest']), 16), queued=True)
        assert self.rpc(0, 'eth_sendRawTransaction', [signed['raw']]) == signed['hash']
        time.sleep(4)
        assert self.heads() == frozen, 'partition finalized a block without four validators'
        unavailable = [self.diagnostics(i, False) for i in range(5)]
        assert self.rpc(3, 'eth_getTransactionByHash', [signed['hash']]) is None
        for index in range(5):
            self.stop(index)
        self.peer_groups = None
        for index in range(5):
            self.start(index, True)
        for index in range(5):
            self.ready(index)
        self.common(max(frozen) + 5)
        for index in range(5):
            self.until(lambda i=index: self.rpc(i, 'eth_getTransactionReceipt', [signed['hash']]))
        return {'mode': 'restart_into_3_plus_2_static_peer_partition', 'headsBeforePartition': before,
                'quorumHealthObservations': unavailable, 'observedPartitionPeers': connections, 'frozenHeads': frozen, 'noMinorityFinalization': True,
                'pendingTransactionRecoveredAndGossipedAfterHeal': signed['hash'], 'checkpoint': self.checkpoint()}

    def audit(self):
        target = min(self.heads())
        self.common(target)
        for index in list(self.processes):
            self.stop(index)
        reports = []
        for index in range(5):
            reports.append(self.cli(['audit', '--genesis', self.root / 'genesis.json',
                                     '--chain-dir', self.work / ('qtsos-%d' % index) / 'chain']))
        return {'allFiveOfflineAudits': reports, 'commonHeightBeforeStop': target}

    def run(self):
        try:
            self.case('five_official_besu_validators', self.bootstrap)
            sample = self.case('cli_transfers_create_call_revert_on_original_chain', self.transactions)
            self.contract = sample['contract']
            self.worker = threading.Thread(target=self.workload_loop, name='local-transactions', daemon=True)
            self.worker.start()
            self.until(lambda: len(self.workload) >= 2 or self.worker_error, timeout=40)
            assert self.worker_error is None, self.worker_error
            for index in range(5):
                self.case('replace_validator_%d_with_qtsos' % index, lambda i=index: self.migrate(i))
                if index == 1:
                    self.case('rollback_second_validator_to_besu', lambda: self.migrate(1, False))
                    self.case('retake_second_validator_with_qtsos', lambda: self.migrate(1))
            self.case('five_qtsos_quorum_and_durable_pool_sigkill_recovery', self.durable_pool_faults)
            self.case('three_plus_two_static_peer_partition_and_heal', self.partition_and_heal)
            if self.args.independent_signers:
                self.case('independent_signer_backup_restore_and_fencing_recovery', self.signer_backup_recovery)
            self.case('independent_besu_reader_full_history_differential', self.independent_reader)
            self.case('all_five_qtsos_offline_certificate_and_state_audit', self.audit)
            self.report['state'] = 'complete'
        except BaseException as error:
            self.report['state'] = 'failed'
            self.report['error'] = str(error)
            raise
        finally:
            self.stop_work.set()
            self.pause_work.clear()
            if self.worker:
                self.worker.join(timeout=65)
            for index in list(self.processes):
                self.stop(index)
            for log in self.logs:
                log.close()
            open_ports = []
            for base in (self.args.rpc_base, self.args.p2p_base):
                for index in range(15):
                    with socket.socket() as probe:
                        probe.settimeout(0.1)
                        if probe.connect_ex(('127.0.0.1', base + index)) == 0:
                            open_ports.append(base + index)
            self.report['ownedProcessesStopped'] = not self.processes
            self.report['remainingListeningPorts'] = open_ports
            if self.signer_root:
                self.report['remainingSignerSockets'] = [str(self.signer_socket(i)) for i in range(5) if self.signer_socket(i).exists()]
                if self.report['remainingSignerSockets']:
                    self.report['state'] = 'failed'
                    self.report['cleanupError'] = 'signer sockets were not cleaned up'
            if open_ports or (self.worker and self.worker.is_alive()):
                self.report['state'] = 'failed'
                self.report['cleanupError'] = 'owned local work did not finish'
            self.save()
        if self.report['state'] != 'complete':
            raise RuntimeError(self.report.get('cleanupError', 'local takeover did not complete'))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--besu-bin', type=Path, required=True)
    parser.add_argument('--java-home', type=Path, required=True)
    parser.add_argument('--test-root', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    parser.add_argument('--rpc-base', type=int, default=18800)
    parser.add_argument('--p2p-base', type=int, default=31600)
    parser.add_argument('--independent-signers', action='store_true', help='Use five isolated signing authorities with fencing and rollback anchors')
    Takeover(parser.parse_args()).run()


if __name__ == '__main__':
    main()
