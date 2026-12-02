#!/usr/bin/env python3
"""Offline CLI acceptance for a stopped, generated chain 188868 only."""
import argparse
import json
from pathlib import Path
import subprocess
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--test-root', type=Path, required=True)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    binary = str(args.binary.resolve())
    root = args.test_root
    public = json.loads((root / 'public.json').read_text())
    genesis = json.loads((root / 'genesis.json').read_text())
    if not public.get('testOnly') or genesis['config']['chainId'] != 188868:
        raise RuntimeError('refusing non-test fixtures')
    baseline = json.loads((root / 'before-cli.json').read_text())
    api = json.loads((root / 'api-report.json').read_text())
    report = {'format': 'QTSOS_CLI_ACCEPTANCE_V1', 'chainId': 188868, 'cases': [],
              'knownNotImplemented': ['post-quantum authentication', 'production validator replacement acceptance']}
    chain_args = ['--genesis', str(root / 'genesis.json'), '--chain-dir', str(root / 'qtsos-chain')]

    def run(command, extra=None, common=True, success=True):
        result = subprocess.run([binary, command] + (chain_args if common else []) + (extra or []),
                                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=30)
        assert (result.returncode == 0) == success, (command, result.returncode, result.stderr)
        if not success:
            return {'exitCode': result.returncode, 'message': result.stderr.strip()}
        return json.loads(result.stdout)

    def equal(a, b):
        assert a == b, (a, b)
        return a

    def persist():
        report['passed'] = sum(c['status'] == 'passed' for c in report['cases'])
        report['failed'] = sum(c['status'] == 'failed' for c in report['cases'])
        report['updatedAtUnix'] = int(time.time())
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report, indent=2) + '\n')

    def case(name, fn):
        try:
            result = {'name': name, 'status': 'passed', 'evidence': fn()}
        except Exception as error:
            result = {'name': name, 'status': 'failed', 'error': str(error)}
        report['cases'].append(result)
        persist()
        print(result['status'].upper(), name, result.get('error', ''), flush=True)

    def capabilities():
        data = run('capabilities', common=False)
        equal(data['validator_signing'], True)
        equal(data['validator_mode_default'], False)
        equal(data['post_quantum_implemented'], False)
        equal(data['ai_security_claim'], False)
        return data

    case('capabilities_are_truthful', capabilities)
    case('status_matches_rpc_checkpoint', lambda: equal(run('status'), baseline['qtsos_status']['chain']))

    def account():
        data = run('account', ['--address', public['sender']])
        equal(int(data['account']['balance'], 16), int(baseline['eth_getBalance'], 16))
        equal(data['account']['nonce'], 7)
        return {'nonce': 7, 'balanceMatchesRpc': True}
    case('account_balance_and_nonce', account)

    def contract():
        data = run('account', ['--address', public['deployedContract']])
        equal(data['account']['code'], baseline['eth_getCode'])
        equal(data['account']['storage_slots'], 1)
        data = run('storage', ['--address', public['deployedContract'], '--slot', '0x0'])
        equal(int(data['value'], 16), int(baseline['eth_getStorageAt'], 16))
        return {'codeMatchesRpc': True, 'slot0': data['value']}
    case('contract_code_and_storage', contract)

    def block_and_receipts():
        tx = next(c['evidence'] for c in api['cases'] if c['name'] == 'create_contract')
        height = int(tx['block'], 16)
        block = run('block', ['--number', str(height)])
        equal(block['transactions'], 1)
        equal(block['execution_verified'], True)
        receipts = run('receipts', ['--number', str(height)])
        equal(len(receipts['receipts']), 1)
        equal(receipts['encoding'], 'canonical_consensus_receipt_envelopes')
        return {'height': height, 'hash': block['header']['hash'], 'receiptCount': 1}
    case('stored_block_and_consensus_receipts', block_and_receipts)

    def audit():
        data = run('audit')
        equal(data['height'], baseline['qtsos_status']['chain']['head']['number'])
        equal(data['stateRoot'], baseline['qtsos_status']['chain']['head']['state_root'])
        equal(data['fullStateRebuild'], True)
        equal(data['certificates'], True)
        return data
    case('offline_certificate_and_current_state_audit', audit)

    def prune():
        data = run('prune-state')
        equal(data['blocksAndReceiptsRetained'], True)
        equal(run('status'), baseline['qtsos_status']['chain'])
        audit()
        block_and_receipts()
        return data
    case('prune_preserves_current_assets_blocks_and_receipts', prune)

    def import_block():
        replay = root / ('cli-replay-' + str(time.time_ns()))
        if replay.exists():
            raise RuntimeError('choose a fresh fixture directory for the CLI import test')
        extra = ['--genesis', str(root / 'genesis.json'), '--chain-dir', str(replay)]
        initialized = run('init', extra, common=False)
        equal(initialized['head']['number'], 0)
        source = run('block', ['--number', '1'])
        block_file = root / 'first-block.rlp'
        block_file.write_bytes(bytes.fromhex(source['raw'][2:]))
        imported = run('import-block', extra + ['--file', str(block_file)], common=False)
        equal(run('status', extra, common=False)['head']['hash'], source['header']['hash'])
        rejected = run('import-block', extra + ['--file', str(block_file)], common=False, success=False)
        equal(run('status', extra, common=False)['head']['number'], 1)
        return {'validImport': imported, 'duplicateRejected': rejected, 'headUnchangedAfterRejection': True}
    case('init_execute_import_and_reject_duplicate', import_block)

    def wrong_genesis():
        wrong = root / 'wrong-genesis.json'
        genesis['config']['chainId'] = 188869
        wrong.write_text(json.dumps(genesis))
        result = run('status', ['--chain-dir', str(root / 'qtsos-chain'), '--genesis', str(wrong)], common=False, success=False)
        equal(run('status'), baseline['qtsos_status']['chain'])
        return result
    case('wrong_chain_config_rejected_without_state_change', wrong_genesis)
    def command_help():
        result = subprocess.run([binary, '--help'], capture_output=True, text=True, timeout=5)
        equal(result.returncode, 0)
        assert all(name in result.stdout for name in ('wallet', 'tx', 'qbft'))
        return {'walletTxAndQbftExposed': True}
    case('wallet_tx_and_qbft_commands_are_exposed', command_help)
    persist()
    print(json.dumps({'passed': report['passed'], 'failed': report['failed']}))
    if report['failed']:
        raise SystemExit(1)


if __name__ == '__main__':
    main()
