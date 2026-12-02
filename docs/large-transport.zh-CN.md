# 大交易、大区块与慢节点保护

QTSOS 的节点资源策略与链规则分开。原链的 Gas、合约大小、London 和 QBFT 校验不因这些策略改变；超过当前网络预算的历史仍可通过离线 `replay` 验证。资源拒绝不会把区块标记为违反原链共识。

## Besu 互操作边界

固定参考 Besu 26.2.0 的 `Framer.frame` 在压缩前检查消息小于 `0xFFFFFF`，接收时也检查 Snappy 声明的解压长度；RLPx frame 的长度字段为24位。双方无法通过提高 QTSOS 的数组常量传输任意大的原始消息。上一轮24 MiB交易/区块属于离线执行样本，不属于未修改Besu的网络互操作能力。

Besu 的 ETH 协议层还有默认10 MiB限制。本地混合验收曾复现：12 MiB区块已在Besu执行并提交，但其 `NewBlockMessage.create` 拒绝广播，日志明确报告12584091大于10485760。测试使用发行包提供的 `--Xeth-max-message-size=16711679` 和 `--Xeth-max-transactions-message-size=16711679` 对齐资源策略；这些是固定26.2.0版本的实验参数，不改变共识规则。测试没有修改Besu代码。保留默认10 MiB设置的Besu不在本轮12 MiB互通结论范围内。

当前使用原有 eth/68 与 istanbul/100 编码，保留压缩帧和解压消息的独立检查，不增加私有分片协议。默认 P2P 消息预算为 `0xFFFFFF - 65536`，留出压缩及封装余量。主动提案默认目标9 MiB，适配Besu默认10 MiB ETH预算；扩大容量的测试配置显式设为14 MiB。两者均额外保留区块头和证书空间，签名前检查实际proposal envelope和压缩后的帧尺寸。收到的提案不套用本地出块目标，而受收包、签名、链规则和执行检查约束。

## 节点预算

`qtsos run --help` 可查看参数，`qtsos_status.resources` 返回生效配置。启动时检查预算相互关系，错误配置在建立数据库和监听端口前拒绝。

| 参数 | 默认值 | 用途 |
| --- | --- | --- |
| `--max-transaction-bytes` | 8 MiB | HTTP/WS admission、pool、eth/68公告取交易上限 |
| `--pool-bytes` | 64 MiB | 交易池原始交易总量；仍受交易数量、账户、TTL及持久化边界限制 |
| `--proposal-target-bytes` | 9 MiB | 本地选交易的出块目标；显式配置14 MiB用于扩大容量的混合测试 |
| `--p2p-message-bytes` | 16711679 | 解压后的单条P2P payload预算 |
| `--gossip-cache-bytes` | 64 MiB | 待广播共识原始消息缓存 |
| `--consensus-retained-bytes` | 256 MiB | 缓存提案、round change、证明及延后一块消息的保守字节估算 |
| `--p2p-processing-slots` | 4 | 全节点分别用于收包处理和发送工作的并发名额 |
| `--p2p-read-timeout-seconds` | 30 | 单帧绝对接收期限，包含空闲或部分帧停滞 |
| `--p2p-write-timeout-seconds` | 10 | 单次发送及flush期限 |
| `--p2p-request-timeout-seconds` | 60 | eth请求的绝对响应期限，Ping/Pong不能延长它 |
| `--p2p-queue-timeout-seconds` | 5 | 处理名额、已解码消息队列等待期限 |
| `--p2p-rate-mib-per-second` | 16 | 每peer按解压payload计量的持续速率，允许4条最大消息的初始突发 |

最大peer数量仍由 `--max-peers` 控制，支持1–32，默认8。每peer读取队列容量为1；全节点收包名额在排队和处理期间一直持有。加密帧先验证MAC和声明长度，超过配置时不等待其完整body；Snappy声明长度在解压分配前检查。底层发送器也拒绝超出24位长度，避免长度截断。

HTTP及WebSocket请求体预算随交易上限计算为 `2 × max_transaction_bytes + 65536`。普通HTTP响应仍有16 MiB上限，WebSocket还受其独立的连接输出队列预算限制，默认4 MiB。较大的区块可查询交易哈希列表，再逐笔获取交易及收据；单次返回所有完整交易对象的请求可能触及响应预算。本轮差分使用完整区块头、交易哈希列表及逐笔收据，不将它解释为任意大小JSON响应均可返回。

读任务在完成Hello和Status验证后独立运行，不因外层会话的 `select!` tick取消而重置帧超时。写阻塞不会使另一方向无期限堆积：写期限、读取队列容量和队列期限共同终止该peer，释放连接名额。正常心跳根据读取期限调整。消息数量仍限制每秒256条。

广播队列只保留固定大小的事件标识；共识原始数据放在独立字节受限缓存中。交易采用eth/68哈希公告，原始内容从有界持久化pool按需提供。公告请求按尺寸拆批，单条大交易独立请求，防止响应软预算只返回首笔后遗漏后续交易。body和receipts响应保留软批量预算，也允许预算内的单条大对象。

签名日志及独立签名器的序列化状态上限统一为256 MiB，读写两端一致；仍先持久化再暴露签名。达到本地保护状态预算会拒绝继续签名，不会清除prepared锁或双签记录。上述字节值衡量原始/序列化数据，不是操作系统RSS硬上限；RLP解码、JSON、加密buffer、索引、EVM及数据库缓存另占内存。连接数量和处理名额也需要按机器容量设置。

新增指标包括 `qtsos_p2p_read_timeouts_total`、`qtsos_p2p_write_timeouts_total`、`qtsos_p2p_queue_drops_total`、`qtsos_p2p_oversize_total`、`qtsos_p2p_rate_limited_total`，以及gossip缓存字节数和可用收发处理名额。日志与RPC字段保持英文。

## 本地验收入口

Rust公共接口测试位于 `crates/node/tests/large_transport.rs`，通过真实RPC、RLPx和主动验证节点运行。Besu混合验证脚本为 `tools/interop/large_transport.py`，固定本地chainId/networkId188868、公开测试密钥、loopback地址，关闭Besu发现及bootnodes。两个QTSOS与三个Besu组成验证集合，另外启动只连接Besu的QTSOS读节点、只连接QTSOS的Besu读节点。

```sh
CARGO_HOME=/private/tmp/revm-client-cargo-home CXXFLAGS=-g0 CARGO_BUILD_JOBS=2 \
  cargo build -p qtsos-node --release --locked --offline --bin qtsos --example shieldbft-fixture

/usr/bin/python3 tools/interop/large_transport.py \
  --binary "$PWD/target/release/qtsos" \
  --fixture-binary "$PWD/target/release/examples/shieldbft-fixture" \
  --besu-bin /absolute/path/besu-26.2.0/bin/besu \
  --java-home /absolute/path/jdk/Contents/Home \
  --test-root /private/tmp/qtsos-large-NEW_RUN \
  --output "$PWD/docs/test-results/large-transport-local.json"
```

根目录必须不存在。脚本保留原配置的700000000 Gas、2147483647合约大小、3秒间隔、10秒超时、30000 epoch和收益地址；更换为公开测试链身份和资金。默认使用4 MiB高熵交易，QTSOS默认提案目标及Besu默认ETH消息预算保持9/10 MiB，要求双方分别实际提出大于8 MiB的区块。扩大容量时另选新目录，并追加：

```sh
--transaction-mib 6 --proposal-target-bytes 14680064 --besu-eth-message-bytes 16711679
```

这组配置要求双方分别提出大于12 MiB区块。两组均比较七个节点的全部共同历史、收据及同高度资产状态。为了在同一块装入两笔交易，测试短暂移除quorum后装载交易并恢复验证节点。Besu调整本地RPC请求体、pool容量，并在扩大容量时调整ETH消息预算，不修改参考客户端代码。只连接一个peer的Besu读节点显式使用 `--sync-min-peers=1`，避免默认同步peer数量门槛阻塞验收。

脚本结束及异常都停止自己创建的进程。结果只覆盖本地固定构建、测试配置和样本，不代表真实服务器或原链实际历史已经通过接管验收。

## 2026-11-29 验收结果

两组使用同一默认二进制，SHA-256为 `fd3039ce7337ca049a9dc0ec3182b29df2c1fcb8dd9995d479e9504c08919025`，已安装到本机 `target/debug/qtsos` 与 `target/release/qtsos`，未启用可选Besu数据库导入工具。

| 配置 | 实际QTSOS提议区块 | 实际Besu提议区块 | 七节点差分 |
| --- | --- | --- | --- |
| 默认提案目标9 MiB，Besu默认10 MiB ETH预算，单笔4 MiB数据 | #6，8389781字节 | #13，8389782字节 | 0–14全部区块字段、4笔收据一致 |
| 显式提案目标14 MiB，双方ETH预算16711679字节，单笔6 MiB数据 | #6，12584086字节 | #13，12584086字节 | 0–14全部区块字段、4笔收据一致 |

两组均为两个QTSOS加三个Besu验证者，并另外加入一个只连接Besu的QTSOS读节点和一个只连接QTSOS的Besu读节点。扩大容量组在运行时额外读取实际peer身份，确认了这两条单peer路径。每个大块均有至少四个不同验证者commit签名。

之后关闭验证服务，将两组的五份资产查询数据库以普通、无peer、无验证者签名的方式重新打开，分别在高度38、53检查所有头高度、哈希及状态根一致；余额、nonce、代码查询前后头高度完全不变，peer数均为0。该停机复查由 `tools/interop/frozen_assets.py` 完成，避免把不同高度的latest查询视为同高度证明。

五项公共接口专项覆盖大交易RPC、持久化恢复、大QBFT提案、后加入节点完整body同步、多笔大交易公告取齐、停止读写的peer清退及加密帧资源边界。完整工作区all-features/release 103项、独立RLPx 6项、严格Clippy、格式与Python语法检查通过。

最终混合网络和停机复查共32个子进程已退出，22个监听端口关闭。保留最终数据库、输入配置、公开测试密钥及报告；两次中间失败运行的冗余数据库已删除，保留失败日志、报告及固定二进制，释放约1.00 GiB。

证据：[汇总](test-results/large-transport-validation.json)、[默认预算组](test-results/large-transport-default.json)、[扩大容量组](test-results/large-transport-aligned.json)、[冻结状态复查](test-results/large-transport-frozen-assets.json)、[实际peer身份](test-results/large-transport-peer-routing.json)、[工作区回归](test-results/large-transport-workspace.log)。
