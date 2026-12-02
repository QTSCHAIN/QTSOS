# QTSOS EVM、JSON-RPC 与内置命令验收

日期：2026-11-27。QTSOS 0.4.0，macOS arm64、Rust 1.91.1，参考客户端为官方 Besu 26.2.0（本机 Java 25）。本轮使用独立测试链 **188868**、固定公开测试密钥和新的测试目录，未提交现网交易或现网投票。机器上的现网同步已停止，下载的链88868数据库和v1备份已按用户要求删除，释放约2.78 GiB；服务器上的Besu未改动。

原始验收结果见 [JSON报告](test-results/rpc-cli-acceptance-v04.json)，脚本见 [RPC验收](../tools/interop/rpc_acceptance.py)、[CLI验收](../tools/interop/cli_acceptance.py)。66项功能检查通过，分为RPC/EVM 32项、交易池14项、真实验证者变更2项、CLI 10项、无peer重启8项；每项可能包含多个字段断言。另有runtime集成测试8项全部通过，Clippy全workspace/all-targets/all-features和格式检查通过。该结果不代表所有Ethereum RPC均已实现或现网全历史已验收。

本页保留0.4历史验收。0.5已新增钱包、签名命令和主动QBFT，当前能力见 [0.5说明](active-qbft-wallet.zh-CN.md)。2026-11-28 又新增 WebSocket 的三类实时订阅、取消和慢连接限制，见 [订阅说明](websocket-subscriptions.zh-CN.md)；下表的缺口描述属于0.4历史。

## 已实测的功能

| 功能 | 验证内容 | 结果 |
|---|---|---|
| 网络、身份、模块 | chainId、network ID、连接数、协议版本、syncing、qtsos_status、rpc_modules、sha3、费用建议 | 通过；费用建议属于本地策略 |
| 转账与格式 | legacy、EIP-2930 type-1、EIP-1559 type-2；QTSOS提交，经P2P交给Besu打包，再由QTSOS执行确认 | 七笔交易序列全部确认，包含一笔预期失败交易 |
| 资产与手续费 | 收款余额、发送者nonce、每笔实际gas×effectiveGasPrice及转账扣款 | 与Besu及独立算式一致 |
| 合约创建 | CREATE部署、新地址、部署收据、runtime代码、之后调用 | 通过；创建合约不等于创建钱包地址 |
| EVM调用 | SSTORE、SLOAD、LOG1、返回值、REVERT、只读调用及估算 | 输出和回滚数据与Besu一致；仿真不落盘 |
| 查询与日志 | 区块哈希/三个root/gas、交易、收据、blockTimestamp、日志地址/topic/OR/通配与blockHash过滤 | 对照通过 |
| JSON-RPC/HTTP | batch、notification、null/string ID、畸形请求、错误参数、大小限制、CORS拒绝 | 通过；未实现方法明确返回错误 |
| 交易池 | nonce gap、pending/queued、重复提交、10%替换、旧hash移除、pending nonce | 通过 |
| 交易拒绝 | 错误chainId、余额不足、未出资账户、内在gas不足、畸形交易、替换费不足 | 明确拒绝，不改变链状态 |
| QBFT查询 | 按高度/哈希查询生成该块的验证者，pending查询下一块验证者 | 与Besu及实际投票变更一致 |
| 内置命令 | capabilities、status、account、storage、block、receipts、init、import-block、audit、prune-state | 通过，包括重复导入/错误链配置的拒绝 |
| 重启 | 无peer独立恢复余额、代码、storage、历史验证者变更及合约仿真 | 通过；内存交易池按已公开策略清空 |

七笔实际交易按nonce 0–6依次为：legacy转账、已有合约写入与日志、type-2转账、type-1 access-list合约调用、部署新合约、调用新合约写入43并发出日志、调用REVERT合约。最后一笔收据status为0，nonce和gas费用正常消耗；该失败是预期执行结果。

最终停止的测试链高度396，状态root为 `0x0a75b7ea93d1119f076803856aab2430274dbedf11d3d56829bfa45cee71ac26`。不同运行的时间戳、高度和区块哈希会变化。

## 投票的验证范围

真实加入投票由测试Besu A发起，第二个测试Besu B已先同步并建立连接。第291块投票生效，第292块开始使用两个验证者；之后A、B对退出B分别提案，第296块投票生效，第297块恢复为一个验证者。QTSOS验证了证书、投票派生集合和完整区块执行，并与Besu逐块核对集合及哈希；修剪和无peer重启后这些历史查询仍一致。

`qbft_getValidatorsByBlockNumber`、`qbft_getValidatorsByBlockHash`已实现。区块查询返回用于生成该块的集合，`pending`返回链头投票应用后用于下一块的集合；切换边界还通过独立runtime回归测试和重启测试覆盖。接口语义参考 [Besu QBFT API](https://github.com/besu-eth/besu-docs/blob/main/docs/private-networks/reference/api/qbft.md)，同时以26.2.0实际行为为对照：它的QBFT `safe/finalized`查询返回-39001，QTSOS将两者作为当前提交链头别名，这项差异已记录。

**QTSOS不能主动发起投票、提案或签署共识消息。** `qbft_proposeValidatorVote`、`qbft_discardValidatorVote`、`qbft_getPendingVotes`返回-32004，并解释未实现主动签名/本地提案；没有返回成功、伪造提案列表或实际投票。五验证者混合运行、防双签、换轮与逐台替换仍未验收。本轮两Besu验证者测试不能替代这些门槛。

## 修复与待实现项

本轮差分发现已确认交易缺少Besu 26.2的 `blockTimestamp` 字段。先增加HTTP回归并观察到 `Null != 区块timestamp`，再在公共交易序列化处修复，使按hash查询和完整区块交易列表均返回正确时间；pending交易不带虚构时间。修复后回归及真实Besu差分均通过。没有修改交易签名、区块编码或区块hash。

| 当前缺口 | 当前行为 |
|---|---|
| 创建钱包地址、Keystore、交易签名CLI | 未实现；`create-address`为未知命令。`account`仅查询已有链状态 |
| eth_sendTransaction、personal解锁/托管签名 | 未实现；返回方法不存在。eth_accounts为空数组，需要钱包在外部签名后提交raw transaction |
| 主动QBFT | 未实现；上述写投票接口明确拒绝 |
| 历史state和pending EVM状态 | 不保留历史state；余额/代码/storage/call只支持当前状态；pending nonce支持交易池投影 |
| WebSocket/订阅、过滤器ID、trace/debug、Engine API | 未实现；不能用rpc_modules的eth声明推断所有eth方法都存在 |
| 抗量子算法、混合认证及所谓AI破解防护 | 未实现；现有接口预留不构成安全能力 |

## 复现步骤

使用新的空测试目录，例如 `QTSOS_RPC_TEST=/tmp/qtsos-rpc-acceptance-new`，不要使用实际链数据或验证者密钥。

```sh
export QTSOS_RPC_TEST=/tmp/qtsos-rpc-acceptance-new
cargo build -p qtsos-node --release --locked
cargo run -p qtsos-node --release --example interop-fixture --locked -- "$QTSOS_RPC_TEST"
```

按 [互操作启动说明](../tools/interop/README.md) 启动Besu A及QTSOS，将示例目录换为 `$QTSOS_RPC_TEST`，二进制用 `target/release/qtsos`。测试网络188868，Besu RPC为127.0.0.1:18545，QTSOS为127.0.0.1:18546，端口31303/31304。执行：

```sh
python3 tools/interop/rpc_acceptance.py --test-root "$QTSOS_RPC_TEST" \
  --output "$QTSOS_RPC_TEST/api-report.json"
```

该阶段会提交公开fixture的七笔交易；已确认的fixture交易重跑时只查询，避免重复nonce。脚本拒绝非loopback地址和任何非188868链。

投票阶段另启动Besu B，使用同一genesis、单独data目录、`besu-candidate-key`、P2P 31306、RPC 18548、API ETH/NET/WEB3/ADMIN/QBFT。其data目录的 `static-nodes.json` 只填写测试Besu A的enode。其余启动参数与A一致；等待B同步并连接后执行：

```sh
python3 tools/interop/rpc_acceptance.py --phase votes --test-root "$QTSOS_RPC_TEST" \
  --output "$QTSOS_RPC_TEST/votes-report.json"
```

此阶段仅向两个测试Besu发起加入/退出投票。完成后停止A、B，确认测试链不再增长，保留QTSOS运行，执行交易池阶段：

```sh
python3 tools/interop/rpc_acceptance.py --phase pool --test-root "$QTSOS_RPC_TEST" \
  --output "$QTSOS_RPC_TEST/pool-report.json"
```

此阶段自动生成 `before-cli.json` 作为离线命令对照，然后停止QTSOS释放数据库锁：

```sh
python3 tools/interop/cli_acceptance.py --binary target/release/qtsos \
  --test-root "$QTSOS_RPC_TEST" --output "$QTSOS_RPC_TEST/cli-report.json"
```

CLI阶段会在测试目录下新建很小的回放数据库，真实执行导入一个块，并对原测试链执行当前状态修剪后再核对区块、收据和状态。随后无peer重启QTSOS，只指向自己的测试数据库：

```sh
target/release/qtsos run --genesis "$QTSOS_RPC_TEST/genesis.json" \
  --chain-dir "$QTSOS_RPC_TEST/qtsos-chain" --node-dir "$QTSOS_RPC_TEST/qtsos-network" \
  --network-id 188868 --p2p-listen 127.0.0.1:31304 --http-listen 127.0.0.1:18546
```

在另一终端核对并在完成后退出测试节点：

```sh
python3 tools/interop/rpc_acceptance.py --phase restart --test-root "$QTSOS_RPC_TEST" \
  --output "$QTSOS_RPC_TEST/restart-report.json"
```

测试中的所有固定私钥都是公开测试向量，不得用于真实资产或现网验证者。本机本轮测试进程均已退出，隔离数据保留用于复查；未恢复现网同步。
