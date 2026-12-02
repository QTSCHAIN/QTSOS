# Besu 26.2.0 双向互操作复现

大交易、大区块、默认/扩大ETH预算、主动QBFT混合验证及慢peer回归见[大块传输说明](../../docs/large-transport.zh-CN.md)，运行 `large_transport.py`；完成运行的数据库可使用 `frozen_assets.py` 以无peer普通节点复查同高度资产。

从创世开始的离线全历史执行及原规则边界验证使用 `history_replay.py` 与 `history-fixture`，步骤见[离线重执行说明](../../docs/offline-history-replay.zh-CN.md)。该流程只接受本地文件，Besu/QTSOS查询节点绑定loopback且不配置任何peer。

五个Besu逐台替换为五个QTSOS、回退、交易池崩溃恢复和分区恢复的自动化流程，见[本地接管验收](../../docs/local-takeover.zh-CN.md)及`takeover.py`。以下保留早期普通节点双向同步复现方式。

此流程使用独立测试链188868：Besu A出块，QTSOS通过原生P2P同步并传播测试交易，Besu B只连接QTSOS同步。测试密钥公开且固定，不能用于实际资产或现网验证者。脚本只允许loopback RPC和此测试链，不接受链88868。

准备官方 [Besu 26.2.0发行包](https://github.com/besu-eth/besu/releases/tag/26.2.0)，并核对发行校验值。本轮在macOS arm64、Rust1.91.1及Temurin Java25运行；设置 `BESU_BIN` 为解压后的绝对路径 `.../bin/besu`，并设置对应 `JAVA_HOME`。以下终端均在仓库根目录，使用相同的 `QTSOS_INTEROP`：

```sh
export QTSOS_INTEROP=/tmp/qtsos-interop-reproduce
cargo build -p qtsos-node --locked
cargo run -p qtsos-node --example interop-fixture --locked -- "$QTSOS_INTEROP"
```

fixture生成器要求新目录或空目录，生成genesis、公开测试密钥和七笔已签交易；拒绝覆盖已有数据。当前fixture增加了第二个Besu候选验证者的公开测试密钥、CREATE/调用/REVERT交易及交易池反例。每次完整重跑应选新目录。

终端A运行唯一验证者Besu：

```sh
"$BESU_BIN" \
  --data-path="$QTSOS_INTEROP/besu-data" \
  --genesis-file="$QTSOS_INTEROP/genesis.json" \
  --node-private-key-file="$QTSOS_INTEROP/besu-test-key" \
  --network-id=188868 --sync-mode=FULL --discovery-enabled=false \
  --p2p-host=127.0.0.1 --p2p-port=31303 \
  --rpc-http-enabled --rpc-http-host=127.0.0.1 --rpc-http-port=18545 \
  --rpc-http-api=ETH,NET,WEB3,ADMIN,QBFT --min-gas-price=0
```

26.2.0无需旧的 `--miner-enabled` 参数；此测试QBFT验证者自动出块。终端B运行QTSOS：

```sh
./target/debug/qtsos run \
  --genesis "$QTSOS_INTEROP/genesis.json" \
  --chain-dir "$QTSOS_INTEROP/qtsos-chain" \
  --node-dir "$QTSOS_INTEROP/qtsos-network" \
  --network-id 188868 --p2p-listen 127.0.0.1:31304 \
  --http-listen 127.0.0.1:18546 \
  --peer 'enode://1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f70beaf8f588b541507fed6a642c5ab42dfdf8120a7f639de5122d47a69a8e8d1@127.0.0.1:31303'
```

终端C从已启动QTSOS的只读RPC取得其enode，配置第二个Besu的唯一静态peer：

```sh
python3 - <<'PY'
import json, os, pathlib, urllib.request
root = pathlib.Path(os.environ['QTSOS_INTEROP']) / 'besu-reader'
root.mkdir(parents=True, exist_ok=True)
request = urllib.request.Request('http://127.0.0.1:18546',
    data=json.dumps({'jsonrpc':'2.0','id':1,'method':'qtsos_status','params':[]}).encode(),
    headers={'Content-Type':'application/json'})
with urllib.request.urlopen(request, timeout=5) as response:
    enode = json.load(response)['result']['enode']
(root / 'static-nodes.json').write_text(json.dumps([enode]) + '\n')
PY
"$BESU_BIN" \
  --data-path="$QTSOS_INTEROP/besu-reader" \
  --genesis-file="$QTSOS_INTEROP/genesis.json" \
  --network-id=188868 --sync-mode=FULL --discovery-enabled=false \
  --p2p-host=127.0.0.1 --p2p-port=31306 \
  --rpc-http-enabled --rpc-http-host=127.0.0.1 --rpc-http-port=18548 \
  --rpc-http-api=ETH,NET,WEB3
```

Besu B不使用fixture验证者密钥。终端D待三方完成握手后提交测试交易并核对结果：

```sh
python3 tools/interop/check_running_nodes.py \
  --besu http://127.0.0.1:18545 --qtsos http://127.0.0.1:18546 \
  --reader http://127.0.0.1:18548 --test-root "$QTSOS_INTEROP" \
  --send-test-transactions --output "$QTSOS_INTEROP/interop-report.json"
```

七笔交易覆盖legacy、type-1和type-2，包含转账、SSTORE/LOG1、合约部署、调用新合约及失败交易。脚本核对共同高度的区块哈希/三种根/gas、全部测试收据及合约日志。去掉发送开关可重复只读核对；共同高度和区块哈希随运行时间变化。

首次同步较慢导致脚本等待超时，可待同步完成后重跑；它按交易哈希跳过已确认交易。脚本未自动启动/停止节点，也未自动证明peer拓扑；唯一静态peer由上述配置保证。完成后分别Ctrl-C退出三个进程。

本轮实际记录见 [三方报告](../../docs/test-results/local-interoperability-v03.json)：共同高度1109、四笔收据及两条日志一致。此记录是普通节点互操作证据，不代表主动QBFT混合验证者验收。

新一轮EVM、JSON-RPC、CLI和验证者变更验收见 [功能验收](../../docs/rpc-cli-acceptance.zh-CN.md)，使用 `rpc_acceptance.py` 和 `cli_acceptance.py`；上述v0.3历史报告使用当时的四笔fixture。
