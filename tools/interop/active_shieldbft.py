#!/usr/bin/env python3
"""Real 2-QTSOS/3-Besu QBFT validator test. Public fixtures and chain 188868 only.
Owns only its child processes; always stops them. Never accesses production peers/data.
"""
import argparse
import json
import os
from pathlib import Path
import signal
import subprocess
import time
import urllib.request


class Test:
    def __init__(self, args):
        self.args = args
        self.root = args.test_root.resolve()
        self.public = json.loads((self.root / 'public.json').read_text())
        genesis = json.loads((self.root / 'genesis.json').read_text())
        if self.public.get('testOnly') is not True or genesis['config']['chainId'] != 188868:
            raise RuntimeError('requires public isolated test fixtures with chainId 188868')
        self.work = self.root / ('mixed-run-' + str(time.time_ns()))
        self.work.mkdir()
        self.processes = {}
        self.logs = []
        self.report = {'format': 'QTSOS_ACTIVE_QBFT_INTEROP_V1', 'chainId': 188868,
                       'topology': '2 QTSOS + 3 Besu 26.2.0 initial validators; sixth candidate QTSOS',
                       'productionTransactions': 0, 'productionVotes': 0, 'cases': [],
                       'workDirectory': str(self.work), 'state': 'running'}
        self.save()

    def save(self):
        self.report['updatedAtUnix'] = int(time.time())
        self.report['passed'] = sum(c['status'] == 'passed' for c in self.report['cases'])
        self.report['failed'] = sum(c['status'] == 'failed' for c in self.report['cases'])
        self.args.output.parent.mkdir(parents=True, exist_ok=True)
        temporary = self.args.output.with_suffix('.tmp')
        temporary.write_text(json.dumps(self.report, indent=2) + '\n')
        temporary.replace(self.args.output)

    def url(self, index):
        return 'http://127.0.0.1:' + str(18700 + index)

    def enode(self, index):
        return 'enode://' + self.public['validators'][index]['publicKey'] + '@127.0.0.1:' + str(31500 + index)

    def rpc(self, index, method, params=None):
        request = urllib.request.Request(self.url(index),
            data=json.dumps({'jsonrpc': '2.0', 'id': 1, 'method': method, 'params': params or []}).encode(),
            headers={'Content-Type': 'application/json'})
        with urllib.request.urlopen(request, timeout=5) as response:
            body = json.load(response)
        if 'error' in body:
            raise AssertionError((index, method, body['error']))
        return body['result']

    def until(self, fn, timeout=45):
        end = time.monotonic() + timeout
        last = None
        while time.monotonic() < end:
            try:
                value = fn()
                if value:
                    return value
            except Exception as error:
                last = str(error)
            time.sleep(0.1)
        raise AssertionError('condition timed out: ' + str(last))

    def case(self, name, fn):
        try:
            evidence = fn()
            item = {'name': name, 'status': 'passed', 'evidence': evidence}
        except Exception as error:
            item = {'name': name, 'status': 'failed', 'error': str(error)}
            self.report['cases'].append(item)
            self.save()
            print('FAILED', name, str(error), flush=True)
            raise
        self.report['cases'].append(item)
        self.save()
        print('PASSED', name, flush=True)
        return evidence

    def cli(self, arguments):
        result = subprocess.run([str(self.args.binary.resolve())] + list(map(str, arguments)),
                                capture_output=True, text=True, timeout=20)
        assert result.returncode == 0, result.stderr
        return json.loads(result.stdout)

    def start(self, index, qtsos):
        directory = self.work / ('node-' + str(index))
        directory.mkdir(exist_ok=True)
        if qtsos:
            peers = ([0] if index == 1 else list(range(5)) if index == 5 else []) + [2, 3, 4]
            peers = sorted(set(p for p in peers if p != index))
            command = [str(self.args.binary.resolve()), 'run', '--genesis', str(self.root / 'genesis.json'),
                       '--chain-dir', str(directory / 'chain'), '--node-dir', str(directory / 'network'),
                       '--network-id', '188868', '--p2p-listen', '127.0.0.1:' + str(31500 + index),
                       '--http-listen', '127.0.0.1:' + str(18700 + index),
                       '--validator-keystore', str(self.root / ('validator-%d.json' % index)),
                       '--validator-password-file', str(self.root / 'password'), '--qbft-vote-rpc']
            for peer in peers:
                command += ['--peer', self.enode(peer)]
            environment = os.environ.copy()
        else:
            (directory / 'static-nodes.json').write_text(json.dumps([self.enode(i) for i in range(2, index)]) + '\n')
            command = [str(self.args.besu_bin.resolve()), '--data-path=' + str(directory),
                       '--genesis-file=' + str(self.root / 'genesis.json'),
                       '--node-private-key-file=' + str(self.root / ('validator-%d.key' % index)),
                       '--network-id=188868', '--sync-mode=FULL', '--discovery-enabled=false',
                       '--p2p-host=127.0.0.1', '--p2p-port=' + str(31500 + index),
                       '--rpc-http-enabled', '--rpc-http-host=127.0.0.1', '--rpc-http-port=' + str(18700 + index),
                       '--rpc-http-api=ETH,NET,WEB3,ADMIN,QBFT,DEBUG', '--min-gas-price=0']
            environment = dict(os.environ, JAVA_HOME=str(self.args.java_home.resolve()), JAVA_OPTS='-Xmx512m')
        log = open(directory / ('qtsos.log' if qtsos else 'besu.log'), 'ab')
        self.logs.append(log)
        process = subprocess.Popen(command, stdout=log, stderr=subprocess.STDOUT, env=environment, start_new_session=True)
        self.processes[index] = process
        return process.pid

    def stop(self, index):
        process = self.processes.pop(index, None)
        if process is not None:
            if process.poll() is None:
                process.send_signal(signal.SIGTERM)
                try:
                    process.wait(timeout=15)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)

    def heads(self, indexes=range(5)):
        return [int(self.rpc(i, 'eth_blockNumber'), 16) for i in indexes]

    def common(self, target, indexes=range(5)):
        return self.until(lambda: (values if min(values := self.heads(indexes)) >= target else False))

    def compare_block(self, height, indexes=range(5)):
        blocks = [self.rpc(i, 'eth_getBlockByNumber', [hex(height), False]) for i in indexes]
        fields = ('hash', 'stateRoot', 'transactionsRoot', 'receiptsRoot', 'gasUsed', 'logsBloom')
        for other in blocks[1:]:
            for field in fields:
                assert blocks[0][field] == other[field], field
        return {key: blocks[0][key] for key in ('hash', 'stateRoot', 'transactionsRoot', 'receiptsRoot')}

    def bootstrap(self):
        for index in range(5):
            self.start(index, index < 2)
        for index in range(5):
            self.until(lambda i=index: self.rpc(i, 'eth_chainId') == hex(188868))
        self.common(10)
        for index in [0, 1]:
            status = self.rpc(index, 'qtsos_status')
            assert status['validatorSigning'] is True
            assert status['consensus']['prepareMessagesSent'] > 0
            assert status['consensus']['commitMessagesSent'] > 0
        found = set()
        proposers = set()
        for height in range(1, 11):
            proof = self.rpc(0, 'qtsos_getBlockSigners', [hex(height)])
            assert len(set(proof['commitSigners'])) >= 4
            found.update(a.lower() for a in proof['commitSigners'])
            proposers.add(self.rpc(0, 'eth_getBlockByNumber', [hex(height), False])['miner'].lower())
            self.compare_block(height)
        addresses = [v['address'].lower() for v in self.public['validators'][:2]]
        assert all(address in found and address in proposers for address in addresses), (addresses, found, proposers)
        return {'matchingBlocks': 10, 'qtsosSigners': addresses, 'bothQtsosProposedAndSealed': True,
                'block10': self.compare_block(10), 'versions': [self.rpc(i, 'web3_clientVersion') for i in range(5)]}

    def transactions(self):
        sender = self.public['validators'][0]['address']
        runtime = '600035600055600054600052600160206000a160206000f3'
        size = len(runtime) // 2
        init = '0x60%02x600c60003960%02x6000f3' % (size, size) + runtime
        receipts = []
        contract = None
        for nonce in range(6):
            tx = {'chainId': 188868, 'nonce': nonce, 'gas': 21000, 'to': '0x' + '00' * 19 + '50', 'value': (nonce + 1) * 1000}
            if nonce in (1, 2):
                tx['type'] = nonce
            if nonce == 2:
                tx.update(maxFeePerGas=3_000_000_000, maxPriorityFeePerGas=1_000_000_000)
            else:
                tx['gasPrice'] = 2_000_000_000
            if nonce == 1:
                tx['accessList'] = [{'address': tx['to'], 'storageKeys': []}]
                tx['gas'] = 30000
            if nonce >= 3:
                tx.update(gas=300000 if nonce == 3 else 100000, value=0)
                tx['to'] = None if nonce == 3 else contract if nonce == 4 else '0x' + '00' * 19 + '61'
                tx['data'] = init if nonce == 3 else '0x' + '00' * 31 + '2b' if nonce == 4 else '0x'
            transaction = self.work / ('transaction-%d.json' % nonce)
            signed_file = self.work / ('signed-%d.json' % nonce)
            transaction.write_text(json.dumps(tx))
            signed = self.cli(['tx', 'sign', '--keystore', self.root / 'validator-0.json', '--password-file', self.root / 'password', '--transaction', transaction, '--out', signed_file])
            assert signed['broadcast'] is False and signed['from'].lower() == sender.lower()
            submitted = self.cli(['tx', 'send', '--rpc', self.url(0), '--file', signed_file])
            assert submitted['hash'] == signed['hash'] and submitted['confirmed'] is False
            found = self.until(lambda: (values if all(values := [self.rpc(i, 'eth_getTransactionReceipt', [signed['hash']]) for i in range(5)]) else False))
            fields = ('blockHash', 'transactionHash', 'gasUsed', 'cumulativeGasUsed', 'status', 'effectiveGasPrice', 'contractAddress', 'logs', 'logsBloom')
            for other in found[1:]:
                for field in fields:
                    assert found[0][field] == other[field], (nonce, field)
            assert found[0]['status'] == ('0x0' if nonce == 5 else '0x1')
            if nonce == 3:
                contract = found[0]['contractAddress']
            self.compare_block(int(found[0]['blockNumber'], 16))
            receipts.append(found[0])
        paid = sum(int(r['gasUsed'], 16) * int(r['effectiveGasPrice'], 16) for r in receipts)
        for i in range(5):
            assert self.rpc(i, 'eth_getCode', [contract, 'latest']) == '0x' + runtime
            assert self.rpc(i, 'eth_getStorageAt', [contract, '0x0', 'latest']) == '0x' + '00' * 31 + '2b'
            assert int(self.rpc(i, 'eth_getBalance', [sender, 'latest']), 16) == 10 ** 24 - 6000 - paid
        return {'transactions': [{'hash': r['transactionHash'], 'block': r['blockNumber'], 'status': r['status'], 'gasUsed': r['gasUsed']} for r in receipts],
                'contract': contract, 'feesWei': str(paid), 'matchingReceiptLogsAndState': True, 'signedByCliAndSubmittedByCli': True}

    def vote(self, index, add):
        candidate = self.public['validators'][5]['address']
        if index < 2:
            assert self.cli(['qbft', 'vote', '--rpc', self.url(index), '--address', candidate, '--action', 'add' if add else 'remove']) is True
        else:
            assert self.rpc(index, 'qbft_proposeValidatorVote', [candidate, add]) is True

    def voting(self):
        self.start(5, True)
        current = min(self.heads())
        self.common(current, range(6))
        assert self.rpc(5, 'qtsos_status')['validatorSigning'] is False
        for i in [0, 1, 2]:
            self.vote(i, True)
        self.until(lambda: all(len(self.rpc(i, 'qbft_getValidatorsByBlockNumber', ['pending'])) == 6 for i in range(6)))
        target = max(self.heads(range(6))) + 7
        self.common(target, range(6))
        assert self.rpc(5, 'qtsos_status')['validatorSigning'] is True
        candidate = self.public['validators'][5]['address'].lower()
        sealed = any(candidate in [a.lower() for a in self.rpc(0, 'qtsos_getBlockSigners', [hex(h)])['commitSigners']] for h in range(target - 6, target + 1))
        assert sealed, 'new QTSOS validator never signed a committed block'
        for i in [0, 1, 2, 3]:
            self.vote(i, False)
        self.until(lambda: all(len(self.rpc(i, 'qbft_getValidatorsByBlockNumber', ['pending'])) == 5 for i in range(6)))
        target = max(self.heads(range(6))) + 3
        self.common(target, range(6))
        assert self.rpc(5, 'qtsos_status')['validatorSigning'] is False
        for i in [0, 1]:
            pending = self.cli(['qbft', 'pending-votes', '--rpc', self.url(i)])
            assert pending[candidate] is False
            assert self.cli(['qbft', 'discard-vote', '--rpc', self.url(i), '--address', candidate]) is True
            assert self.cli(['qbft', 'pending-votes', '--rpc', self.url(i)]) == {}
        return {'addedAndRemovedCandidate': candidate, 'newValidatorContributedCommitSeals': True, 'finalValidatorCount': 5, 'verifiedThrough': target}

    def restart(self):
        old = self.rpc(1, 'qtsos_status')
        self.stop(1)
        self.start(1, True)
        target = max(self.heads([0, 2, 3, 4])) + 4
        self.common(target)
        status = self.rpc(1, 'qtsos_status')
        assert status['validatorSigning'] is True and status['consensus']['address'] == old['consensus']['address']
        return {'checkpointAndSignerRecovered': True, 'mixedNetworkContinued': True, 'block': self.compare_block(target)}

    def faults(self):
        self.stop(2)
        target = max(self.heads([0, 1, 3, 4])) + 7
        self.common(target, [0, 1, 3, 4])
        proofs = [self.rpc(0, 'qtsos_getBlockSigners', [hex(h)]) for h in range(target - 6, target + 1)]
        assert any(proof['round'] > 0 for proof in proofs), 'missing proposer did not cause round change'
        for proof in proofs:
            assert len(set(proof['commitSigners'])) >= 4
        self.stop(3)
        time.sleep(1)
        frozen = self.heads([0, 1, 4])
        time.sleep(3)
        assert self.heads([0, 1, 4]) == frozen, 'three of five validators committed below quorum'
        self.start(3, False)
        self.until(lambda: self.rpc(3, 'eth_chainId') == hex(188868))
        self.common(max(frozen) + 3, [0, 1, 3, 4])
        return {'fourOfFiveContinue': True, 'nonzeroRoundObserved': True, 'threeOfFiveStall': True,
                'recoverAfterValidatorReturns': True, 'frozenHeads': frozen}

    def run(self):
        try:
            self.case('real_mixed_qbft_proposals_prepares_commits', self.bootstrap)
            self.case('wallet_cli_transactions_create_call_and_revert', self.transactions)
            self.case('active_vote_cli_add_remove_discard_and_candidate_signing', self.voting)
            self.case('validator_restart_with_signing_journal', self.restart)
            self.case('mixed_round_change_quorum_loss_and_recovery', self.faults)
            self.report['state'] = 'complete'
        except BaseException as error:
            self.report['state'] = 'failed'
            self.report['error'] = str(error)
            raise
        finally:
            for index in list(self.processes):
                self.stop(index)
            for log in self.logs:
                log.close()
            self.report['ownedProcessesStopped'] = True
            self.save()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--besu-bin', type=Path, required=True)
    parser.add_argument('--java-home', type=Path, required=True)
    parser.add_argument('--test-root', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    Test(parser.parse_args()).run()


if __name__ == '__main__':
    main()
