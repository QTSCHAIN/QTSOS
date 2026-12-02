#!/usr/bin/env python3
"""Real large-message interop. Public chain 188868, loopback-only, owned processes only."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import random
import subprocess
import time
import urllib.request
from active_shieldbft import Test


def sha(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


class Large(Test):
    def url(self, index):
        return 'http://127.0.0.1:%d' % (self.args.rpc_base + index)

    def enode(self, index):
        return 'enode://%s@127.0.0.1:%d' % (self.public['validators'][index]['publicKey'], self.args.p2p_base + index)

    def rpc(self, index, method, params=None):
        request = urllib.request.Request(self.url(index), json.dumps({
            'jsonrpc': '2.0', 'id': 1, 'method': method, 'params': params or []}).encode(),
            {'Content-Type': 'application/json'})
        with urllib.request.urlopen(request, timeout=60) as response:
            result = json.load(response)
        if 'error' in result:
            raise AssertionError((index, method, result['error']))
        return result['result']

    def start(self, index, qtsos):
        directory = self.work / ('node-%d' % index)
        directory.mkdir(exist_ok=True)
        if qtsos:
            peers = [2] if index == 5 else [i for i in range(5) if i != index]
            command = [self.args.binary.resolve(), 'run', '--genesis', self.root / 'genesis.json',
                       '--chain-dir', directory / 'chain', '--node-dir', directory / 'network',
                       '--network-id', '188868', '--p2p-listen', '127.0.0.1:%d' % (self.args.p2p_base + index),
                       '--http-listen', '127.0.0.1:%d' % (self.args.rpc_base + index)]
            if self.args.proposal_target_bytes!=9*1024*1024:
                command += ['--proposal-target-bytes',str(self.args.proposal_target_bytes)]
            if index < 2:
                command += ['--validator-keystore', self.root / ('validator-%d.json' % index),
                            '--validator-password-file', self.root / 'password']
            for peer in peers:
                command += ['--peer', self.enode(peer)]
            environment = os.environ.copy()
        else:
            peers = [0] if index == 6 else [i for i in range(5) if i != index]
            (directory / 'static-nodes.json').write_text(json.dumps([self.enode(i) for i in peers]))
            command = [self.args.besu_bin.resolve(), '--data-path=' + str(directory),
                       '--genesis-file=' + str(self.root / 'genesis.json'),
                       '--node-private-key-file=' + str(self.root / ('validator-%d.key' % (5 if index == 6 else index))),
                       '--network-id=188868', '--sync-mode=FULL', '--discovery-enabled=false', '--bootnodes=',
                       '--sync-min-peers=1',
                       '--nat-method=NONE', '--p2p-host=127.0.0.1', '--p2p-interface=127.0.0.1',
                       '--p2p-port=%d' % (self.args.p2p_base + index), '--rpc-http-enabled',
                       '--rpc-http-host=127.0.0.1', '--rpc-http-port=%d' % (self.args.rpc_base + index),
                       '--rpc-http-api=ETH,NET,WEB3,ADMIN,QBFT,DEBUG', '--min-gas-price=0',
                       '--rpc-http-max-request-content-length=33554432', '--tx-pool-layer-max-capacity=67108864']
            if self.args.besu_eth_message_bytes!=10485760:
                command += ['--Xeth-max-message-size=%d'%self.args.besu_eth_message_bytes,
                            '--Xeth-max-transactions-message-size=%d'%self.args.besu_eth_message_bytes]
            environment = dict(os.environ, JAVA_HOME=str(self.args.java_home.resolve()), JAVA_OPTS='-Xmx768m')
        output = open(directory / ('qtsos.log' if qtsos else 'besu.log'), 'ab')
        self.logs.append(output)
        process = subprocess.Popen(list(map(str, command)), stdout=output, stderr=subprocess.STDOUT,
                                   env=environment, start_new_session=True)
        self.processes[index] = process
        self.report.setdefault('ownedPids', []).append(process.pid)
        return process.pid

    def ready(self, index):
        self.until(lambda: self.rpc(index, 'eth_chainId') == hex(188868), timeout=120)

    def sign(self, nonce, seed, kind):
        # Deterministic high-entropy input exercises real compressed-wire byte use.
        data = random.Random(seed).randbytes(self.args.transaction_mib * 1024 * 1024)
        tx = {'chainId': 188868, 'nonce': nonce, 'type': kind, 'gas': 120000000,
              'to': '0x' + '99' * 20, 'value': 0, 'data': '0x' + data.hex()}
        if kind == 2:
            tx.update(maxFeePerGas=3000000000, maxPriorityFeePerGas=1000000000)
        else:
            tx['gasPrice'] = 2000000000
        source = self.work / ('unsigned-%d.json' % nonce)
        source.write_text(json.dumps(tx))
        signed = self.cli(['tx', 'sign', '--keystore', self.root / 'validator-0.json',
                           '--password-file', self.root / 'password', '--transaction', source])
        source.unlink()
        return signed

    def large_phase(self, expected_client, attempt):
        sender = self.public['validators'][0]['address']
        nonce = int(self.rpc(0, 'eth_getTransactionCount', [sender, 'pending']), 16)
        txs = [self.sign(nonce + i, 9000 + nonce + i, i * 2) for i in range(2)]
        # Freeze quorum immediately after the predecessor of the desired proposer.
        predecessor = self.public['validators'][4 if expected_client == 'QTSOS' else 1]['address'].lower()
        def predecessor_head():
            block = self.rpc(0, 'eth_getBlockByNumber', ['latest', False])
            return block if block['miner'].lower() == predecessor and int(time.time()) - int(block['timestamp'], 16) < 2 else False
        parent = self.until(predecessor_head, timeout=150)
        self.stop(4)
        self.stop(3)
        height = int(self.rpc(0, 'eth_blockNumber'), 16)
        time.sleep(.3)
        assert int(self.rpc(0, 'eth_blockNumber'), 16) == height, 'three-of-five unexpectedly finalized'
        ingress = 0 if expected_client == 'QTSOS' else 2
        for tx in txs:
            assert self.rpc(ingress, 'eth_sendRawTransaction', [tx['raw']]) == tx['hash']
        self.start(3, False)
        self.ready(3)
        receipts = [self.until(lambda tx=tx: self.rpc(0, 'eth_getTransactionReceipt', [tx['hash']]), timeout=150) for tx in txs]
        assert receipts[0]['blockNumber'] == receipts[1]['blockNumber'], 'large transactions split across blocks'
        number = int(receipts[0]['blockNumber'], 16)
        self.common(number, [0, 1, 2, 3])
        block = self.rpc(0, 'eth_getBlockByNumber', [hex(number), False])
        assert int(block['size'], 16) > 2 * self.args.transaction_mib * 1024 * 1024
        proof = self.rpc(0, 'qtsos_getBlockSigners', [hex(number)])
        assert len(set(proof['commitSigners'])) >= 4
        producer = 'QTSOS' if block['miner'].lower() in [v['address'].lower() for v in self.public['validators'][:2]] else 'Besu'
        self.start(4, False)
        self.ready(4)
        self.common(number)
        self.compare_block(number)
        item = {'requestedProducer': expected_client, 'actualProducer': producer, 'height': number,
                'parentWhenQuorumPaused': parent['hash'], 'bytes': int(block['size'], 16), 'gasUsed': int(block['gasUsed'], 16),
                'hash': block['hash'], 'transactions': [tx['hash'] for tx in txs], 'proof': proof,
                'ingressClient': expected_client, 'attempt': attempt}
        self.report.setdefault('largeBlocks', []).append(item)
        self.save()
        return item

    def differential(self):
        target = min(self.heads())
        self.start(5, True)  # QTSOS receives full bodies from Besu 2.
        self.start(6, False)  # Besu receives full bodies only from QTSOS 0.
        self.ready(5)
        self.ready(6)
        self.until(lambda: min(self.heads(range(7)))>=target,timeout=150)
        fields = ('hash', 'parentHash', 'stateRoot', 'transactionsRoot', 'receiptsRoot', 'gasUsed',
                  'gasLimit', 'logsBloom', 'baseFeePerGas', 'timestamp', 'miner', 'transactions')
        receipt_fields = ('transactionHash', 'transactionIndex', 'blockHash', 'blockNumber', 'from', 'to',
                          'contractAddress', 'gasUsed', 'cumulativeGasUsed', 'status', 'logs', 'logsBloom', 'type', 'effectiveGasPrice')
        chain_digest = hashlib.sha256()
        receipts = 0
        for number in range(target + 1):
            blocks = [self.rpc(i, 'eth_getBlockByNumber', [hex(number), False]) for i in range(7)]
            for other in blocks[1:]:
                for field in fields:
                    assert blocks[0][field] == other[field], (number, field)
            chain_digest.update(json.dumps({k: blocks[0][k] for k in fields}, sort_keys=True).encode())
            for tx_hash in blocks[0]['transactions']:
                values = [self.rpc(i, 'eth_getTransactionReceipt', [tx_hash]) for i in range(7)]
                for other in values[1:]:
                    for field in receipt_fields:
                        assert values[0][field] == other[field], (tx_hash, field)
                receipts += 1
        # Final-state-only RPCs need a fixed head: remove quorum, then catch readers up.
        self.stop(4)
        self.stop(3)
        fixed = max(self.heads([0, 1, 2]))
        self.common(fixed, [0, 1, 2, 5, 6])
        for address in [self.public['validators'][0]['address'], '0x' + '99' * 20,
                        '0x0000000000000000000000000000000000001000']:
            for method in ('eth_getBalance', 'eth_getTransactionCount', 'eth_getCode'):
                values = [self.rpc(i, method, [address, 'latest']) for i in [0, 1, 2, 5, 6]]
                assert all(value == values[0] for value in values), (address, method)
        return {'verifiedFrom': 0, 'verifiedThrough': target, 'matchingReceipts': receipts,
                'allSevenNodeDigest': chain_digest.hexdigest(), 'qtsosReaderOnlyBesuPeer': True,
                'besuReaderOnlyQtsosPeer': True, 'matchingFinalAssetStateAt': fixed}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('binary', 'fixture-binary', 'besu-bin', 'java-home', 'test-root', 'output'):
        parser.add_argument('--' + name, type=Path, required=True)
    parser.add_argument('--rpc-base', type=int, default=19300)
    parser.add_argument('--p2p-base', type=int, default=32300)
    parser.add_argument('--transaction-mib',type=int,choices=[4,6],default=4)
    parser.add_argument('--proposal-target-bytes',type=int,default=9*1024*1024)
    parser.add_argument('--besu-eth-message-bytes',type=int,default=10485760)
    args = parser.parse_args()
    if args.proposal_target_bytes<2*args.transaction_mib*1024*1024+131072:
        raise SystemExit('proposal target is too small for this test batch')
    if args.test_root.exists():
        raise SystemExit('test root must be new')
    subprocess.run([str(args.fixture_binary.resolve()), str(args.test_root.resolve())], check=True)
    path = args.test_root / 'genesis.json'
    genesis = json.loads(path.read_text())
    genesis['gasLimit'] = '0x29b92700'
    genesis['config']['contractSizeLimit'] = 2147483647
    genesis['config']['zeroBaseFee'] = False
    genesis['config']['baseFeePerGas'] = '0x5F5E100'
    genesis['config']['qbft'].update(blockperiodseconds=3, requesttimeoutseconds=10)
    path.write_text(json.dumps(genesis, indent=2))
    run = Large(args)
    run.report.update(binarySha256=sha(args.binary), harnessSha256=sha(__file__),
                      transactionPayloadMiB=args.transaction_mib, proposalTargetBytes=args.proposal_target_bytes,
                      besuEthMessageBudgetBytes=args.besu_eth_message_bytes, besuDefaultEthMessageBudgetBytes=10485760,
                      topology='2 QTSOS + 3 Besu validators; late QTSOS and Besu readers',
                      genesisSha256=sha(path), state='running')
    try:
        for i in range(5):
            run.start(i, i < 2)
        for i in range(5):
            run.ready(i)
        run.common(3)
        for client in ('QTSOS', 'Besu'):
            found = False
            for attempt in range(1, 4):
                result = run.case('large-%s-%d' % (client, attempt), lambda: run.large_phase(client, attempt))
                if result['actualProducer'] == client:
                    found = True
                    break
            assert found, ('requested client never proposed the large block', client)
        run.case('seven-node-native-sync-and-differential', run.differential)
        run.report['state'] = 'passed'
    except BaseException as error:
        run.report['state'] = 'failed'
        run.report['error'] = repr(error)
        raise
    finally:
        run.report['metrics'] = {}
        for i in [0, 1, 5]:
            if i in run.processes and run.processes[i].poll() is None:
                try:
                    with urllib.request.urlopen(run.url(i) + '/metrics', timeout=10) as response:
                        run.report['metrics'][str(i)] = response.read().decode()
                except OSError:
                    pass
        for i in list(run.processes):
            run.stop(i)
        for output in run.logs:
            output.close()
        run.report['ownedProcessesStopped'] = True
        run.save()


if __name__ == '__main__':
    main()
