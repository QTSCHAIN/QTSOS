# QTSOS 网络、交易池与RPC

日期：2026-11-28，版本0.5.0。默认普通节点，可显式启用主动QBFT和本地投票；抗量子尚未接入。新增命令、限制与验收见 [钱包和主动QBFT](shieldbft-wallet.zh-CN.md)。

## 原生网络

`run`接收静态enode并建立TCP/RLPx连接，进行ECIES、Hello和eth/68 Status握手。校验Hello身份、网络ID、创世哈希及当前支持profile的fork ID，再获取远端tip和本地已确认锚点。网络ID需显式对应现网，不能一概视为chainId；本链提供值恰为88868。

RLPx传输复用固定Reth提交的7份源码，保留许可证和来源摘要；只适配包、字节类型及公钥转换，见 [来源记录](../vendor/reth-ecies/PROVENANCE.json)。QTSOS自己实现eth/68会话、请求关联、同步和服务，使用自己的QBFT哈希与执行规则，不使用Reth默认PoS链模型或数据库。

同步最多按512个头、128个体批量请求，以request ID校验响应；按顺序构造区块并走 `Chain::import`。对端因响应大小只返回前缀时重新请求剩余后缀。父链、证书、交易或执行结果不符即断开该peer，保留最后一个已通过校验的块。对于空交易根与空ommers根唯一确定的空body，直接构建空body后走相同完整验证；不下载冗余body。静态peer失败后以0.5秒到30秒退避重连。

同时提供GetBlockHeaders、GetBlockBodies、GetReceipts和GetPooledTransactions服务，接收Transactions、NewPooledTransactionHashes、NewBlock及NewBlockHashes。交易按哈希去重，不回传给已知来源。历史追赶期间合并区块公告，避免逐块广播；同步与RPC共用本地状态。

普通节点协商eth/68；配置验证者时再协商istanbul/100。已与Besu26.2.0完成隔离互操作。没有UDP发现、DNS发现、snap同步、自动NAT或公网地址探测。默认8个连接，配置范围1–32。Hello、握手、Snappy解压、包大小、请求项数/ID、超时和接收速率有界；这些机制不构成公开负载或安全审计结论。

## 交易池

准入检查规范编码、链ID、签名与low-S、EOA、nonce、余额、最大费用、内在gas及区块gas限制。不执行合约作为准入成功条件：一笔有效交易可以在链上形成失败收据。

同一发送者按nonce排序，连续且当前fee cap足够的部分为pending，nonce缺口或低于当前basefee的交易为queued。当前状态加全部池内最大费用预留不能超过余额。`eth_getTransactionCount(...,"pending")`返回连续可执行序列之后的nonce，不代表pending状态已真正落盘。

同nonce替换要求fee cap和priority cap都至少上调10%，向上取整且至少1 wei。默认拒绝零fee cap；这是本地准入策略，不改变区块有效性。收到新区块后删除已确认/过期/失效交易并重验余额预留，替换不影响其他nonce。

默认上限4096笔、64 MiB、单笔8 MiB、每账户64笔、nonce gap 64、时效1小时。正常节点在`node-dir/txpool`使用同步WAL持久保存原始交易和最初入池时间，同nonce替换原子提交。重启时依据当前链状态和限额恢复pending/queued，剔除已确认、过期及失效交易，原有TTL不会重置。P2P重连交换池哈希并补取缺失交易。接受/传播只表示本地入池，不表示已打包或成功执行。格式、恢复预算和验收见[本地接管](local-takeover.zh-CN.md)。

## HTTP JSON-RPC

默认 `127.0.0.1:8545`，通过 `--http-listen`指定监听地址。跨域Origin须用 `--http-cors-origin`显式允许。没有HTTP账户解锁或托管签名；本地投票管理须显式启用并绑定loopback。`eth_sendRawTransaction`需提供完整签名交易。

| 类别 | 方法 |
|---|---|
| 身份与网络 | web3_clientVersion、web3_sha3、net_version、net_peerCount、net_listening、eth_chainId、eth_protocolVersion |
| 链状态 | eth_blockNumber、eth_syncing、eth_getBalance、eth_getTransactionCount、eth_getCode、eth_getStorageAt |
| 历史区块/交易 | eth_getBlockByNumber、eth_getBlockByHash、eth_getBlockTransactionCountByNumber/Hash、eth_getTransactionByHash、eth_getTransactionReceipt |
| 调用与交易 | eth_call、eth_estimateGas、eth_sendRawTransaction、eth_gasPrice、eth_maxPriorityFeePerGas、eth_feeHistory |
| 日志与本地状态 | eth_getLogs、eth_accounts、txpool_status、txpool_content、qtsos_status、qtsos_stateHistory、qtsos_rpcCapabilities、rpc_modules |
| QBFT查询和管理 | qbft_getValidatorsByBlockNumber、qbft_getValidatorsByBlockHash、qtsos_getBlockSigners；显式启用后支持qbft_proposeValidatorVote、qbft_discardValidatorVote、qbft_getPendingVotes |

支持JSON-RPC 2.0单条、批量和notification。未知方法返回-32601，参数错误-32602；查询未保存的历史状态返回-32001。最新状态标签latest/safe/finalized对应当前ShieldBFT提交链头，历史区块和收据仍可查。可通过 `--history-state-window` 配置持久化历史状态窗口，默认1且包含链头；窗口内支持历史余额、nonce、代码、storage及call/estimateGas，支持EIP-1898对象选择。扩大窗口不会恢复已丢弃状态。pending余额/代码/storage/call不支持；pending nonce单独投影。eth_accounts为空数组。参数数量、支持范围与错误见[RPC兼容性矩阵](rpc-compatibility.md)，配置、修剪及v3到v2的显式回退见[历史状态](state-history.md)。

QBFT按块查询返回生成该块时的验证者；`qbft_getValidatorsByBlockNumber("pending")`返回应用链头投票之后、用于下一块的验证者。历史查询从已验证区块的extraData读取，pending从已提交验证者快照读取。`safe/finalized`作为当前提交链头别名；本轮实测Besu26.2.0的两个QBFT标签返回-39001，不能按新版文档假定其支持。配置active验证者并通过 `--qbft-vote-rpc`开启本机管理后，`qbft_proposeValidatorVote`和`qbft_discardValidatorVote`持久保存/撤销本地提案，`qbft_getPendingVotes`读取本地提案；否则返回-32004。true仅代表本地接受管理操作，生效须实际多数区块投票。

已确认交易在按哈希查询和完整区块交易列表中均提供 `blockTimestamp`，与包含它的区块时间一致；pending交易不伪造区块时间。

eth_call和gas估算仅仿真，不改变账户、storage或链头；调用允许显式零gasPrice。估算不是入池或打包承诺，提交仍须通过余额/nonce/费用检查。RPC调用gas最多500万，feeHistory最多128块/20个percentile，日志查询最多2048块/4096条；gasPrice/priority费建议目前使用本地1 Gwei优先费策略。

HTTP输入按 `2 × max_transaction_bytes + 65536` 限额（默认16 MiB加64 KiB）、批量32条、结果16 MiB、并发8，读取/处理有时限。入口在读取请求体前取得并发配额，过载429；慢请求会终止。执行工作即使HTTP超时也保留配额直到结束。WebSocket 与 HTTP 共用监听端口，支持 `/` 与 `/ws`、相同普通 RPC 方法、三类实时订阅及取消，见 [WebSocket 订阅](websocket-subscriptions.zh-CN.md)。HTTP 和 WebSocket 已支持日志、区块、待处理交易的轮询过滤器 ID、增量查询、全量日志查询和卸载，范围、过期与恢复见[轮询过滤器](rpc-filters.md)。trace 和调试写接口仍未实现。

进程退出停止监听和peer任务，并等待已派发的执行工作结束；若等待超时会返回未释放数据库的错误。不要同时启动两个写同一chain目录的进程。运行期间应使用RPC，CLI打开数据库会与写锁冲突。

## 本轮证据与边界

- 独立测试链188868完成66项功能检查，包含七笔实际交易、合约部署/回滚、真实Besu验证者加入/退出、交易池及无peer重启，见 [验收说明](rpc-cli-acceptance.zh-CN.md) 和 [报告](test-results/rpc-cli-acceptance-v04.json)。投票由Besu测试验证者发起，QTSOS只验证结果。

- 本机QTSOS双节点经真实RLPx下载执行、断点恢复、交易传播；错误网络/请求ID、Snappy限额及HTTP慢请求回归。
- 官方Besu26.2.0 → QTSOS → 第二个Besu；独立链188868共同高度1109哈希/状态根一致。四笔legacy/type-1/type-2和两条合约日志逐字段一致，见 [报告](test-results/local-interoperability-v03.json)。
- 用户提供的现网静态peer完成握手并验证第1–3块；没有现网交易或验证者签名，见 [报告](test-results/chain-88868-native-v03.json)。
- 上游6项ECIES、EIP-8、握手及超时测试通过；本机测试不能替代全历史、持续运行、公开负载、协议审计和五验证者接管验收。

隔离联调可通过 [测试fixture](../crates/node/examples/interop-fixture.rs) 和 [对照脚本](../tools/interop/check_running_nodes.py) 复现。该脚本只接受loopback上的独立测试链188868，发送测试交易需显式开关；不得使用其公开测试密钥运行真实验证者。

## 统一接管预检、健康检查与指标

`run`在同一HTTP监听端口提供以下只读接口，默认仍为回环地址。HTTP诊断接口与JSON-RPC/WS共用显式Origin允许列表，响应禁用缓存。

| 入口 | 含义 |
|---|---|
| `GET /health/live` | HTTP事件循环能够响应且节点未进入停机；200表示存活，503表示停机。无需链锁或RPC工作配额 |
| `GET /health`、`GET /health/ready` | 相同的统一健康报告；组合就绪为200，否则503 |
| `GET /metrics` | Prometheus文本0.0.4指标；正常抓取200，节点未就绪时仍提供指标 |
| JSON-RPC `qtsos_health`，参数`[]` | 与HTTP健康报告使用同一评估逻辑 |
| JSON-RPC `qtsos_preflight`，参数`[request]` | 核对期望链、规则、验证者、参考检查点和所处接管阶段 |
| `qtsos doctor` | 从操作者指定的genesis和可信参考RPC构造预检请求；不执行停机、授权或签名 |

健康报告分别返回`rpc.ready`、`sync.ready`、`validator.ready`及各自`reasons`。RPC检查链/交易池的可访问性、写入不确定标记、服务失败和共享RPC配额；同步检查最近已验证链头的时间、最高已知peer高度及冲突、连接中已知tip和固定同步上限。没有peer证据的普通节点不会仅因`eth_syncing=false`被判定为同步完成。单验证者可使用自身已验证的链推进作为来源，启动时有一个最大链头年龄窗口的创世引导例外。

验证者检查配置、下一块的成员资格、同步状态、连接中验证者的法定数量、签名状态与链头对齐，以及最近10秒内的签名器检查结果。连接存在不证明对方一定投票；实际提案、commit贡献和最终确认仍由接管验收核对。默认最大链头年龄30秒，可通过`--health-max-head-age-seconds`调整，范围1–86400；它是健康评估参数，不改变链上时间或共识规则。

健康读取不会等待正在执行的区块让出状态锁，繁忙时返回`assessmentComplete:false`和`state_busy`，就绪为false，应稍后重试。状态相关指标此时可缺省，资源和计数指标仍可抓取。健康和指标有独立的2个诊断工作配额及2秒处理时限；它们不会占用8个RPC配额。长任务超时后继续持有对应配额直到实际结束。`/health/live`独立于上述配额，能够在慢RPC请求占满入口时继续回应。

### 接管阶段与规则

`warmup`要求节点未配置验证者、链身份和规则符合期望、同步就绪、目标验证者属于下一块集合，并包含指定的本地规范检查点。`validator`另外要求运行中的身份匹配、验证者就绪，并主动检查签名器/本地签名日志；启用`requireIndependentSigner`时必须使用有效的独立签名会话。健康轮询使用最近的检查结果，验证者阶段预检会实际查询当前授权，不产生共识签名。

请求必须包含`chainId`、`networkId`、`genesisHash`、`validator`、`phase`、`rules`、`checkpoint`；`requireIndependentSigner`默认false且仅适用于验证者阶段。`checkpoint`包含十进制`number`、`hash`、`stateRoot`。`rules`包含固定profile `london-qbft-header-v1`、`blockPeriodSeconds`、`requestTimeoutSeconds`、`epochLength`、`contractSizeLimit`、`miningBeneficiary`。这些参数部分不编码在创世区块头中，因此预检单独比对。未知字段、缺失必填字段和错误类型被拒绝。检查失败返回`eligible:false`和原因，格式有效的失败评估属于正常JSON-RPC结果。

CLI会先核对参考节点的chain ID、network ID和创世哈希，再取得指定高度的区块哈希与状态根，向目标节点调用同一个`qtsos_preflight`。未指定`--checkpoint`时使用参考节点当前高度；规则期望来自`--genesis`，不能通过仅查询参考节点的区块推断其所有启动配置。需要完整的原始genesis及独立的配置清单。

```sh
# 示例仅使用隔离链188868。目标是普通预同步节点，参考是仍运行的本地验证节点。
./target/debug/qtsos doctor \
  --genesis /tmp/qts-test/genesis.json --network-id 188868 \
  --rpc http://127.0.0.1:18810 --reference-rpc http://127.0.0.1:18801 \
  --validator 0x0000000000000000000000000000000000000001 \
  --checkpoint 16 --phase warmup

# 完成旧节点停机、独立签名器接管和新验证者启动后，检查实际运行身份。
./target/debug/qtsos doctor \
  --genesis /tmp/qts-test/genesis.json --network-id 188868 \
  --rpc http://127.0.0.1:18800 --reference-rpc http://127.0.0.1:18801 \
  --validator 0x0000000000000000000000000000000000000001 \
  --checkpoint 16 --phase validator --require-independent-signer
```

示例地址应替换为fixture中对应验证者的公开地址。完成评估时stdout为JSON，`eligible:true`退出0，失败评估退出非零；连接、响应或配置解析失败也退出非零，错误在stderr。结果仅反映检查时的本地资格，不授予签名权；`oldInstanceExclusivity:"external"`明确表示旧实例排他条件由外部交接流程核对。本地验收会检查旧子进程确实退出、撤销旧签名会话并等待交接高度前进。未修改的Besu和原始私钥副本不受QTSOS签名器epoch控制。

### 指标范围

指标包括运行时长、已验证链头及年龄、三类就绪状态、peer/连接中验证者数量/quorum、池pending/queued/字节数、实际导入块数、入池交易数、RPC/导入/交易准入尝试及失败计数、延迟直方图、当前RPC配额占用、HTTP过载、WS连接/订阅当前值与累计值、共识轮次/提案/commit/换轮及独立签名器epoch。

计数器自本进程启动起计算，重启重置；重复入池尝试计入尝试数，仍在池中的相同交易不增加准入数。导入耗时涵盖验证、执行和提交，不宣称是纯EVM执行时间。直方图使用累计桶及一致的count/sum快照；格式参照 [Prometheus官方规范](https://prometheus.io/docs/instrumenting/exposition_formats/)。指标不使用地址、交易哈希、请求ID等动态标签，不输出凭据、私钥或prepared原始消息。健康检查属于轻量运行状态评估，不代替数据库审计、历史重执行或独立安全审查。

本轮[汇总验收](test-results/health-validation.json)和[逐阶段接管报告](test-results/health-takeover-local.json)记录95项工作区回归、5项最终诊断测试及14阶段真实混合客户端流程通过。覆盖RPC入口过载时的独立存活/指标访问、相同创世哈希但规则不同的拒绝、两种接管阶段、当前独立签名授权以及实际指标和资源释放；全部在本地链188868完成并关闭测试服务。

大交易、共识大提案、加密帧限制、收发队列及慢peer保护的配置和本地Besu验收见[大块传输说明](large-transport.zh-CN.md)。默认提案目标9 MiB配合Besu默认10 MiB ETH消息预算；扩大到14 MiB目标前需统一参与节点的消息预算。
