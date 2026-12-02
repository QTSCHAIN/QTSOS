#!/usr/bin/env python3
"""Functional RPC acceptance on generated, loopback-only chain 188868.

Submits ONLY the public test fixture transactions. Never accepts chain 88868.
Nodes are managed by the caller; --phase pool requires a stopped Besu producer.
"""
import argparse
import ipaddress
import json
from pathlib import Path
import time
import urllib.error
import urllib.parse
import urllib.request


class Suite:
    def __init__(self, args):
        self.args = args
        self.public = json.loads((args.test_root / 'public.json').read_text())
        if self.public.get('testOnly') is not True or self.public['chainId'] != 188868:
            raise RuntimeError('expected generated test-only chain 188868 fixtures')
        self.report = {'format': 'QTSOS_RPC_ACCEPTANCE_V1', 'chainId': 188868,
                       'phase': args.phase, 'cases': [], 'productionTransactions': 0,
                       'activeQbftSigning': False, 'postQuantumImplemented': False}
        urls = [args.qtsos] + ([args.besu] if args.phase in ('api', 'votes') else [])
        if args.phase == 'votes':
            urls.append(args.besu_candidate)
        for url in urls:
            host = urllib.parse.urlparse(url).hostname
            if host != 'localhost' and not ipaddress.ip_address(host).is_loopback:
                raise RuntimeError('loopback test nodes only')
            if int(self.rpc(url, 'eth_chainId'), 16) != 188868:
                raise RuntimeError('refusing any chain other than 188868')
        self.persist()

    def persist(self):
        self.report['updatedAtUnix'] = int(time.time())
        self.report['passed'] = sum(c['status'] == 'passed' for c in self.report['cases'])
        self.report['failed'] = sum(c['status'] == 'failed' for c in self.report['cases'])
        self.args.output.parent.mkdir(parents=True, exist_ok=True)
        self.args.output.write_text(json.dumps(self.report, indent=2) + '\n')

    def http(self, url, value, origin=None, raw=False):
        headers = {'Content-Type': 'application/json'}
        if origin:
            headers['Origin'] = origin
        data = value.encode() if raw else json.dumps(value).encode()
        request = urllib.request.Request(url, data=data, headers=headers)
        try:
            response = urllib.request.urlopen(request, timeout=10)
        except urllib.error.HTTPError as error:
            response = error
        with response:
            body = response.read()
            return response.status, json.loads(body) if body and body[:1] in (b'{', b'[') else None

    def response(self, url, method, params=None):
        status, body = self.http(url, {'jsonrpc': '2.0', 'id': 1, 'method': method, 'params': params or []})
        assert status == 200, (status, body)
        assert body['id'] == 1 and body['jsonrpc'] == '2.0', body
        return body

    def rpc(self, url, method, params=None):
        response = self.response(url, method, params)
        if 'error' in response:
            raise AssertionError((method, response['error']))
        return response['result']

    def q(self, method, params=None):
        return self.rpc(self.args.qtsos, method, params)

    def b(self, method, params=None):
        return self.rpc(self.args.besu, method, params)

    def case(self, name, fn):
        try:
            evidence = fn()
            result = {'name': name, 'status': 'passed', 'evidence': evidence}
        except Exception as error:
            result = {'name': name, 'status': 'failed', 'error': str(error)}
        self.report['cases'].append(result)
        self.persist()
        print(result['status'].upper(), name, result.get('error', ''), flush=True)
        return result['status'] == 'passed'

    def equal(self, a, b):
        assert a == b, {'qtsos': a, 'reference': b}
        return a

    def compare(self, method, params=None):
        return self.equal(self.q(method, params), self.b(method, params))

    def error(self, method, params, code):
        response = self.response(self.args.qtsos, method, params)
        assert response.get('error', {}).get('code') == code, response
        return response['error']

    def wait_receipt(self, tx_hash):
        deadline = time.monotonic() + 40
        while time.monotonic() < deadline:
            receipts = [self.q('eth_getTransactionReceipt', [tx_hash]), self.b('eth_getTransactionReceipt', [tx_hash])]
            if all(receipts):
                return receipts
            time.sleep(0.2)
        raise AssertionError('receipt not confirmed on both test nodes: ' + tx_hash)

    def transaction(self, nonce):
        raw = (self.args.test_root / ('tx%d.hex' % nonce)).read_text().strip()
        expected = self.q('web3_sha3', [raw])
        if self.q('eth_getTransactionReceipt', [expected]) is None:
            self.equal(self.q('eth_sendRawTransaction', [raw]), expected)
        ours, reference = self.wait_receipt(expected)
        for field in ('transactionHash', 'transactionIndex', 'blockHash', 'blockNumber', 'from', 'to',
                      'gasUsed', 'cumulativeGasUsed', 'status', 'type', 'logsBloom', 'logs',
                      'effectiveGasPrice', 'contractAddress'):
            self.equal(ours.get(field), reference.get(field))
        self.equal(ours['status'], '0x0' if nonce == 6 else '0x1')
        if nonce == 4:
            self.equal(ours['contractAddress'].lower(), self.public['deployedContract'].lower())
        actual = self.q('eth_getTransactionByHash', [expected])
        expected_tx = self.b('eth_getTransactionByHash', [expected])
        for field in ('hash', 'nonce', 'from', 'to', 'value', 'gas', 'gasPrice', 'input', 'type', 'v', 'r', 's',
                      'blockHash', 'blockNumber', 'blockTimestamp', 'transactionIndex', 'accessList', 'maxFeePerGas', 'maxPriorityFeePerGas'):
            self.equal(actual.get(field), expected_tx.get(field))
        return {'hash': expected, 'block': ours['blockNumber'], 'gasUsed': ours['gasUsed'],
                'status': ours['status'], 'contractAddress': ours['contractAddress'], 'logs': len(ours['logs'])}

    def call_readonly(self):
        address = self.public['contract']
        before = self.q('eth_getStorageAt', [address, '0x0', 'latest'])
        result = self.compare('eth_call', [{'from': self.public['sender'], 'to': address}, 'latest'])
        self.equal(result, '0x' + '00' * 31 + '2a')
        self.equal(self.q('eth_getStorageAt', [address, '0x0', 'latest']), before)
        return {'output': result, 'slotUnchanged': True}

    def estimate(self, creation=False):
        call = {'from': self.public['sender']}
        if creation:
            call['data'] = self.public['initCode']
            output = self.public['runtimeCode']
        else:
            call['to'] = self.public['contract']
            output = '0x' + '00' * 31 + '2a'
        gas = self.q('eth_estimateGas', [call])
        call['gas'] = gas
        self.equal(self.compare('eth_call', [call, 'latest']), output)
        assert 21000 <= int(gas, 16) < 300000, gas
        return {'qtsosEstimate': gas, 'besuEstimate': self.b('eth_estimateGas', [call]), 'exactEstimatedGasSucceedsOnBoth': True}

    def revert(self):
        call = {'from': self.public['sender'], 'to': self.public['revertContract']}
        evidence = {}
        for method in ('eth_call', 'eth_estimateGas'):
            ours = self.response(self.args.qtsos, method, [call, 'latest'])
            reference = self.response(self.args.besu, method, [call, 'latest'])
            self.equal(ours['error']['data'], '0xdeadbeef')
            self.equal(ours['error']['data'], reference['error']['data'])
            evidence[method] = ours['error']
        return evidence

    def contract_state(self):
        address = self.public['deployedContract']
        self.equal(self.compare('eth_getCode', [address, 'latest']), self.public['runtimeCode'])
        value = self.compare('eth_getStorageAt', [address, '0x0', 'latest'])
        self.equal(value, '0x' + '00' * 31 + '2b')
        return {'codeMatches': True, 'slot0': value}

    def balances(self):
        sender = self.public['sender']
        self.equal(self.compare('eth_getTransactionCount', [sender, 'latest']), '0x7')
        balance = int(self.compare('eth_getBalance', [sender, 'latest']), 16)
        paid = 0
        for nonce in range(7):
            tx_hash = self.q('web3_sha3', [(self.args.test_root / ('tx%d.hex' % nonce)).read_text().strip()])
            receipt = self.q('eth_getTransactionReceipt', [tx_hash])
            paid += int(receipt['gasUsed'], 16) * int(receipt['effectiveGasPrice'], 16)
        self.equal(balance, int(self.public['initialSenderBalance']) - 3000 - paid)
        self.equal(int(self.compare('eth_getBalance', ['0x' + '00' * 19 + '50', 'latest']), 16), 3000)
        return {'senderNonce': 7, 'feesWei': str(paid), 'senderBalanceWei': str(balance), 'receivedWei': 3000}

    def common_block(self):
        number = min(int(self.q('eth_blockNumber'), 16), int(self.b('eth_blockNumber'), 16))
        ours = self.q('eth_getBlockByNumber', [hex(number), True])
        reference = self.b('eth_getBlockByNumber', [hex(number), True])
        for field in ('hash', 'parentHash', 'stateRoot', 'transactionsRoot', 'receiptsRoot', 'gasUsed', 'gasLimit',
                      'logsBloom', 'extraData', 'timestamp', 'miner', 'baseFeePerGas', 'transactions', 'uncles'):
            self.equal(ours.get(field), reference.get(field))
        self.equal(self.q('eth_getBlockByHash', [ours['hash'], True]), ours)
        for method, selector in [('eth_getBlockTransactionCountByNumber', hex(number)), ('eth_getBlockTransactionCountByHash', ours['hash'])]:
            self.compare(method, [selector])
        self.report['commonHeight'] = number
        return {'number': number, 'hash': ours['hash'], 'stateRoot': ours['stateRoot']}

    def logs(self):
        results = []
        for address in [self.public['contract'], self.public['deployedContract']]:
            all_logs = self.compare('eth_getLogs', [{'fromBlock': '0x0', 'toBlock': 'latest', 'address': address}])
            assert all_logs, address
            entry = all_logs[0]
            for topics in [[entry['topics'][0]], [None], [[entry['topics'][0], '0x' + 'ff' * 32]], [[]]]:
                self.compare('eth_getLogs', [{'blockHash': entry['blockHash'], 'address': [address], 'topics': topics}])
            self.equal(self.compare('eth_getLogs', [{'blockHash': entry['blockHash'], 'topics': ['0x' + 'ff' * 32]}]), [])
            results.extend(all_logs)
        self.error('eth_getLogs', [{'blockHash': results[0]['blockHash'], 'fromBlock': '0x0'}], -32602)
        return {'matchingLogs': len(results), 'addressTopicAndBlockHashFilters': True}

    def fee_history(self):
        tx_hash = self.q('web3_sha3', [(self.args.test_root / 'tx2.hex').read_text().strip()])
        block = self.q('eth_getTransactionReceipt', [tx_hash])['blockNumber']
        ours = self.q('eth_feeHistory', ['0x1', block, [0, 50, 100]])
        reference = self.b('eth_feeHistory', ['0x1', block, [0, 50, 100]])
        for field in ('oldestBlock', 'baseFeePerGas', 'gasUsedRatio', 'reward'):
            self.equal(ours[field], reference[field])
        return ours

    def protocol(self):
        url = self.args.qtsos
        def check(value, code, raw=False):
            status, body = self.http(url, value, raw=raw)
            assert status == 200 and body['error']['code'] == code, (status, body)
        check('{', -32700, raw=True)
        check([], -32600)
        check([{}] * 33, -32600)
        check({'jsonrpc': '1.0', 'id': 1, 'method': 'eth_chainId'}, -32600)
        check({'jsonrpc': '2.0', 'id': True, 'method': 'eth_chainId'}, -32600)
        check({'jsonrpc': '2.0', 'id': 1, 'method': 'eth_chainId', 'params': {}}, -32602)
        status, body = self.http(url, {'jsonrpc': '2.0', 'method': 'eth_chainId'})
        assert status == 204 and body is None, (status, body)
        status, body = self.http(url, [
            {'jsonrpc': '2.0', 'id': 'query', 'method': 'eth_chainId'},
            {'jsonrpc': '2.0', 'method': 'eth_blockNumber'},
            {'jsonrpc': '2.0', 'id': None, 'method': 'absent_method'}])
        assert status == 200 and len(body) == 2 and body[0]['id'] == 'query' and body[1]['id'] is None, body
        self.equal(body[1]['error']['code'], -32601)
        status, _ = self.http(url, {}, origin='https://unapproved.example')
        self.equal(status, 403)
        status, _ = self.http(url, ' ' * (2 * 1024 * 1024 + 1), raw=True)
        self.equal(status, 413)
        return {'parseAndRequestErrors': True, 'batchAndNotifications': True, 'corsRejected': True, 'oversizeBodyRejected': True}

    def qbft_read(self):
        genesis = self.q('eth_getBlockByNumber', ['0x0', False])
        expected = [self.public['sender'].lower()]
        for tag in ('earliest', 'latest', 'pending'):
            self.equal([a.lower() for a in self.compare('qbft_getValidatorsByBlockNumber', [tag])], expected)
        extensions = {}
        for tag in ('safe', 'finalized'):
            self.equal([a.lower() for a in self.q('qbft_getValidatorsByBlockNumber', [tag])], expected)
            extensions[tag] = self.response(self.args.besu, 'qbft_getValidatorsByBlockNumber', [tag])
        self.equal(self.compare('qbft_getValidatorsByBlockHash', [genesis['hash']]), self.q('qbft_getValidatorsByBlockNumber', ['earliest']))
        return {'initialValidators': expected, 'earliestLatestPendingAndHashMatchBesu': True, 'besu262ExtensionTagResponses': extensions}

    def node_status_and_fees(self):
        self.equal(self.q('net_listening'), True)
        assert int(self.q('net_peerCount'), 16) >= 1
        self.equal(self.q('eth_protocolVersion'), '0x44')
        self.equal(self.q('eth_syncing'), False)
        status = self.q('qtsos_status')
        self.equal(status['validatorSigning'], False)
        self.equal(status['postQuantumImplemented'], False)
        self.equal(status['chain']['chain_id'], 188868)
        modules = self.q('rpc_modules')
        assert all(name in modules for name in ('eth', 'net', 'web3', 'txpool', 'qbft', 'qtsos')), modules
        priority = self.q('eth_maxPriorityFeePerGas')
        price = self.q('eth_gasPrice')
        assert int(price, 16) >= int(priority, 16) > 0
        return {'modules': modules, 'gasPrice': price, 'maxPriorityFeePerGas': priority,
                'suggestionsAreLocalPolicy': True, 'validatorSigning': False}

    def missing_lookups(self):
        unknown = '0x' + 'ff' * 32
        for method, params in [('eth_getBlockByHash', [unknown, False]),
                               ('eth_getTransactionByHash', [unknown]),
                               ('eth_getTransactionReceipt', [unknown]),
                               ('eth_getBlockTransactionCountByHash', [unknown]),
                               ('eth_getBlockByNumber', ['0xffffffffff', False])]:
            self.equal(self.compare(method, params), None)
        return {'unknownBlockAndTransactionReturnNull': True}

    def api(self):
        self.report['versions'] = [self.q('web3_clientVersion'), self.b('web3_clientVersion')]
        for method, params in [('eth_chainId', []), ('net_version', []), ('web3_sha3', ['0x']), ('eth_accounts', [])]:
            self.case(method, lambda m=method, p=params: self.compare(m, p))
        self.case('call_writes_are_discarded', self.call_readonly)
        self.case('estimate_call_gas_replayed_exactly', self.estimate)
        self.case('estimate_create_gas_and_readonly_initcode', lambda: self.estimate(True))
        self.case('revert_data_preserved_for_call_and_estimate', self.revert)
        for nonce, label in enumerate(('legacy_transfer', 'contract_store_log_return', 'type2_transfer',
                                      'type1_access_list', 'create_contract', 'call_created_contract', 'reverted_transaction')):
            if not self.case(label, lambda n=nonce: self.transaction(n)):
                raise RuntimeError('dependent transaction sequence stopped; inspect report')
        self.case('created_code_and_storage', self.contract_state)
        self.case('balances_nonces_and_exact_fee_accounting', self.balances)
        self.case('block_hash_roots_and_lookup', self.common_block)
        self.case('log_filters_match_besu', self.logs)
        self.case('fee_history_matches_besu', self.fee_history)
        self.case('jsonrpc_http_protocol_and_limits', self.protocol)
        self.case('qbft_validator_queries', self.qbft_read)
        self.case('node_status_modules_and_fee_suggestions', self.node_status_and_fees)
        self.case('missing_block_and_transaction_lookups', self.missing_lookups)
        self.case('active_vote_is_not_falsely_accepted', lambda: self.error('qbft_proposeValidatorVote', [self.public['validatorCandidate'], True], -32004))
        self.case('old_state_explicitly_unavailable', lambda: self.error('eth_getBalance', [self.public['sender'], '0x0'], -32001))
        self.case('invalid_data_input_mismatch', lambda: self.error('eth_call', [{'data': '0x01', 'input': '0x02'}], -32602))
        self.case('invalid_fee_fields', lambda: self.error('eth_call', [{'gasPrice': '0x1', 'maxFeePerGas': '0x2'}], -32602))
        self.case('rpc_call_gas_limit', lambda: self.error('eth_call', [{'gas': hex(5_000_001)}], -32005))
        self.case('personal_signing_explicitly_missing', lambda: self.error('eth_sendTransaction', [{}], -32601))
        self.case('noncanonical_quantity_rejected', lambda: self.error('eth_getStorageAt', [self.public['contract'], '0x00'], -32602))
        self.case('pending_state_explicitly_unavailable', lambda: self.error('eth_getBalance', [self.public['sender'], 'pending'], -32001))

    def pool(self):
        cases = json.loads((self.args.test_root / 'pool-cases.json').read_text())
        head = self.q('eth_blockNumber')
        time.sleep(1.2)
        self.equal(self.q('eth_blockNumber'), head)
        self.equal(self.q('eth_getTransactionCount', [self.public['sender'], 'latest']), '0x7')
        self.report['frozenHead'] = head
        def submit(name):
            return self.equal(self.q('eth_sendRawTransaction', [cases[name]['raw']]), cases[name]['hash'])
        for name in ('wrongChain', 'overspend', 'unfunded', 'intrinsicGas'):
            self.case('reject_' + name, lambda n=name: self.error('eth_sendRawTransaction', [cases[n]['raw']], -32000))
        self.case('reject_malformed_raw', lambda: self.error('eth_sendRawTransaction', ['0x01'], -32000))
        self.case('future_nonce_queued', lambda: (submit('future'), self.equal(self.q('txpool_status'), {'pending': '0x0', 'queued': '0x1'})))
        self.case('duplicate_idempotent', lambda: submit('future'))
        self.case('underpriced_replacement_rejected', lambda: self.error('eth_sendRawTransaction', [cases['underpriced']['raw']], -32000))
        self.case('replacement_accepted', lambda: submit('replacement'))
        self.case('replaced_hash_removed', lambda: self.equal(self.q('eth_getTransactionByHash', [cases['future']['hash']]), None))
        self.case('fill_nonce_gap', lambda: (submit('gap7'), submit('gap8'), self.equal(self.q('txpool_status'), {'pending': '0x3', 'queued': '0x0'})))
        self.case('pending_nonce_includes_pool', lambda: self.equal(self.q('eth_getTransactionCount', [self.public['sender'], 'pending']), '0xa'))
        def content():
            pool = self.q('txpool_content')
            self.equal(pool['queued'], {})
            txs = pool['pending'][self.public['sender'].lower()]
            self.equal(sorted(txs), ['7', '8', '9'])
            for tx in txs.values():
                self.equal(tx['blockHash'], None)
                self.equal(tx['blockNumber'], None)
                assert tx.get('blockTimestamp') is None, tx
            return {'nonces': sorted(txs), 'pendingTransactionHasNoBlock': True}
        self.case('pool_content', content)
        self.case('admission_does_not_change_chain', lambda: self.equal(self.q('eth_blockNumber'), head))
        if not self.report['failed']:
            snapshot = {}
            for method, params in [
                ('qtsos_status', []),
                ('eth_getBalance', [self.public['sender'], 'latest']),
                ('eth_getCode', [self.public['deployedContract'], 'latest']),
                ('eth_getStorageAt', [self.public['deployedContract'], '0x0', 'latest']),
                ('eth_getTransactionCount', [self.public['sender'], 'pending']),
                ('txpool_status', []),
            ]:
                snapshot[method] = self.q(method, params)
            (self.args.test_root / 'before-cli.json').write_text(json.dumps(snapshot, indent=2) + '\n')

    def vote_transition(self, add):
        candidate = self.public['validatorCandidate']
        before = int(self.q('eth_blockNumber'), 16)
        self.equal(self.b('qbft_proposeValidatorVote', [candidate, add]), True)
        if not add:
            self.equal(self.rpc(self.args.besu_candidate, 'qbft_proposeValidatorVote', [candidate, False]), True)
        expected = sorted([self.public['sender'].lower()] + ([candidate.lower()] if add else []))
        deadline = time.monotonic() + 45
        while time.monotonic() < deadline:
            validators = sorted(a.lower() for a in self.q('qbft_getValidatorsByBlockNumber', ['pending']))
            after = int(self.q('eth_blockNumber'), 16)
            if validators == expected and after >= before + 4:
                break
            time.sleep(0.2)
        else:
            raise AssertionError('validator transition did not complete: ' + str((add, validators, after)))
        transition = None
        for height in range(before + 1, after + 1):
            validators = self.compare('qbft_getValidatorsByBlockNumber', [hex(height)])
            block = self.q('eth_getBlockByNumber', [hex(height), False])
            self.equal(validators, self.compare('qbft_getValidatorsByBlockHash', [block['hash']]))
            if sorted(a.lower() for a in validators) == expected and transition is None:
                transition = height
        assert transition is not None, (before, after, expected)
        self.equal(self.b('qbft_discardValidatorVote', [candidate]), True)
        if not add:
            self.equal(self.rpc(self.args.besu_candidate, 'qbft_discardValidatorVote', [candidate]), True)
        self.equal(self.q('eth_getBlockByNumber', [hex(after), False])['hash'], self.b('eth_getBlockByNumber', [hex(after), False])['hash'])
        return {'voteAppliedAtBlock': transition - 1, 'firstBlockWithNewValidators': transition,
                'validators': expected, 'verifiedThrough': after, 'voteOrigin': 'Besu test validators only'}

    def votes(self):
        self.case('observe_real_validator_addition', lambda: self.vote_transition(True))
        if self.report['failed']:
            raise RuntimeError('addition failed; do not attempt removal')
        self.case('observe_real_validator_removal', lambda: self.vote_transition(False))

    def restart(self):
        before = json.loads((self.args.test_root / 'before-cli.json').read_text())
        self.case('checkpoint_identical', lambda: self.equal(self.q('qtsos_status')['chain'], before['qtsos_status']['chain']))
        self.case('balance_persisted', lambda: self.equal(self.q('eth_getBalance', [self.public['sender'], 'latest']), before['eth_getBalance']))
        def code_storage():
            self.equal(self.q('eth_getCode', [self.public['deployedContract'], 'latest']), before['eth_getCode'])
            return self.equal(self.q('eth_getStorageAt', [self.public['deployedContract'], '0x0', 'latest']), before['eth_getStorageAt'])
        self.case('code_and_storage_persisted', code_storage)
        def validators():
            votes = json.loads((self.args.test_root / 'votes-report.json').read_text())
            for case in votes['cases']:
                evidence = case['evidence']
                self.equal(sorted(self.q('qbft_getValidatorsByBlockNumber', [hex(evidence['firstBlockWithNewValidators'])])), evidence['validators'])
            return self.equal(self.q('qbft_getValidatorsByBlockNumber', ['pending']), [self.public['sender'].lower()])
        self.case('historical_validator_transitions_persisted', validators)
        self.case('pool_intentionally_volatile', lambda: self.equal(self.q('txpool_status'), {'pending': '0x0', 'queued': '0x0'}))
        self.case('pending_nonce_resets_to_confirmed', lambda: self.equal(self.q('eth_getTransactionCount', [self.public['sender'], 'pending']), '0x7'))
        self.case('no_upstream_peers', lambda: self.equal(self.q('net_peerCount'), '0x0'))
        def simulation():
            word = '0x' + '00' * 31 + '2c'
            self.equal(self.q('eth_call', [{'to': self.public['deployedContract'], 'data': word}, 'latest']), word)
            return self.equal(self.q('eth_getStorageAt', [self.public['deployedContract'], '0x0', 'latest']), before['eth_getStorageAt'])
        self.case('revm_simulation_from_persisted_code_is_readonly', simulation)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--qtsos', default='http://127.0.0.1:18546')
    parser.add_argument('--besu', default='http://127.0.0.1:18545')
    parser.add_argument('--besu-candidate', default='http://127.0.0.1:18548')
    parser.add_argument('--test-root', required=True, type=Path)
    parser.add_argument('--output', required=True, type=Path)
    parser.add_argument('--phase', choices=['api', 'pool', 'votes', 'restart'], default='api')
    args = parser.parse_args()
    suite = Suite(args)
    if args.phase == 'api':
        suite.api()
    elif args.phase == 'pool':
        suite.pool()
    elif args.phase == 'votes':
        suite.votes()
    else:
        suite.restart()
    suite.persist()
    print(json.dumps({'passed': suite.report['passed'], 'failed': suite.report['failed']}))
    if suite.report['failed']:
        raise SystemExit(1)


if __name__ == '__main__':
    main()
