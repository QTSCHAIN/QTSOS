# QTSOS WebSocket JSON-RPC

WebSocket 与 HTTP 共用 `run --http-listen` 的监听地址，支持路径 `/` 和 `/ws`。默认只监听本机：`http://127.0.0.1:8545/`、`ws://127.0.0.1:8545/`。不需要另开端口。普通查询和发送原始交易可直接通过 WebSocket 调用；方法权限、只读模拟、链状态限制与 HTTP 相同。

本阶段只使用本地临时链和公开测试密钥，不配置或连接现网 peer。

## 订阅协议

```json
{"jsonrpc":"2.0","id":1,"method":"eth_subscribe","params":["newHeads"]}
{"jsonrpc":"2.0","id":2,"method":"eth_subscribe","params":["logs",{"address":"0x00000000000000000000000000000000000000c0","topics":[null,["0x0000000000000000000000000000000000000000000000000000000000000022"]]}]}
{"jsonrpc":"2.0","id":3,"method":"eth_subscribe","params":["newPendingTransactions"]}
```

每条成功请求返回独立的随机十六进制订阅 ID。通知格式采用 [Ethereum JSON-RPC 的订阅格式](https://geth.ethereum.org/docs/interacting-with-geth/rpc/pubsub)：

```json
{"jsonrpc":"2.0","id":3,"result":"0x0123456789abcdef0123456789abcdef"}
{"jsonrpc":"2.0","method":"eth_subscription","params":{"subscription":"0x0123456789abcdef0123456789abcdef","result":"0x0000000000000000000000000000000000000000000000000000000000000001"}}
```

| 主题 | QTSOS 的触发时机和内容 |
|---|---|
| `newHeads` | 区块通过 QBFT 证书、完整执行和原子数据库提交后发送标准区块头。覆盖本节点共识提交与 P2P 同步导入。按导入顺序发送每一个新提交区块，包含空块；不包含完整交易列表、`size`、`uncles`、`totalDifficulty` |
| `logs` | 仅发送已提交区块收据中的日志。包括地址、topics、data、blockHash/Number、transactionHash/Index、logIndex、removed 等；回滚交易没有日志 |
| `newPendingTransactions` | 原始交易通过当前池准入规则、持久化成功后发送哈希。覆盖本地 RPC 和 P2P 入池，包含被接受的未来 nonce 排队交易。仍在池中的相同哈希重复提交不重复发送；被接受的提价替换作为新哈希发送；排队交易晋升不再次发送 |

QTSOS 不在节点内解锁账户替用户签名，交易主题包含所有通过准入的池交易。该主题不保证交易最终打包，也不代表其他节点已经接收。重启恢复交易池不产生历史通知。

`logs` 可省略过滤对象。`address` 支持单地址或地址数组，`topics` 最多四个位置，位置之间为 AND，同一位置数组为 OR，`null` 为该位置通配。空地址数组、空 topic 选择数组及含 `null` 的 topic 选择数组为通配；日志仍须具有过滤器指定的位置数。地址数组及每个 topic 选择数组最多 1024 项。HTTP 与 WebSocket 共用过滤逻辑。

实时日志订阅只接受 `address`、`topics`，拒绝 `fromBlock`、`toBlock`、`blockHash` 和未知字段；历史数据使用 `eth_getLogs`。当前 QBFT profile 不支持链重组，已提交日志的 `removed` 为 `false`，没有模拟的 removed 通知。

## 取消、断开和恢复

```json
{"jsonrpc":"2.0","id":4,"method":"eth_unsubscribe","params":["0x0123456789abcdef0123456789abcdef"]}
```

成功删除本连接的订阅返回 `true`；未知、已删除或其他连接的 ID 返回 `false`。取消确认之后不再发送该订阅的新通知。此前已经排队的通知可以出现在确认之前。

订阅归属于连接。断开、服务停机或超限关闭时，释放连接和订阅配额。重连需要重新订阅，旧 ID 不可恢复。新订阅不会补发已有区块、日志或池内容；内部序列截点和提交使用同一把状态锁，订阅确认先于本连接随后处理的事件通知。

应用应保存最后处理的区块号及哈希，重连后先重新订阅并缓存实时事件，再查询当前链头，按范围用 `eth_getBlockByNumber` / `eth_getLogs` 补齐缺口并去重，然后消费缓存。日志可按 `(blockHash, transactionHash, logIndex)` 去重。历史日志查询仍受每次 2048 块、4096 条结果限制，密集区间应进一步分批。离线期间的未打包交易不能从区块历史重放，可查询当前 `txpool_content` 作为补充，但无法重建已淘汰交易。

支持标准 JSON-RPC 批量调用（最多 32 条）及 notification。没有请求 ID 的 `eth_subscribe` 不分配订阅，避免创建调用方无法取消的资源。HTTP 调用订阅方法返回 method not found；没有新增 HTTP 轮询过滤器 ID 接口。

## 资源边界

| 项目 | 默认限制 |
|---|---|
| 同时连接 | 每监听器 32 |
| 订阅 | 每连接 64、全服务 1024 |
| 待发送队列 | 每连接最多 128 条、4 MiB，字节配额包含正在写入的消息；单条输出也受此字节上限限制 |
| 输入 | 单条消息及单个frame上限为 `2 × max_transaction_bytes + 65536`，默认16 MiB加64 KiB；仅接受文本JSON-RPC |
| JSON-RPC 工作 | 与 HTTP 共用 8 个工作配额；单次处理 15 秒，在途阻塞任务直到实际结束才释放配额 |
| 慢写 | 取得发送预算、排队和单次 socket 写入各有 5 秒时限 |
| 心跳 | 每 15 秒发送 Ping，匹配的 Pong 最迟 30 秒返回；空闲但正常回应心跳的连接保留 |
| 节点事件积压 | 独立于共识报文的固定 256 条广播缓冲；落后导致关闭，不静默丢事件 |
| 单块日志展开 | 最多 8 MiB 原始收据、4096 条日志，超限关闭该连接，应用改用范围更小的历史 RPC 查询恢复 |

握手时连接配额耗尽返回 HTTP 429；订阅配额耗尽返回 JSON-RPC `-32005`。发送超限、慢写、心跳超时或事件积压时关闭连接，能正常写出关闭帧时使用 1013；网络已经阻塞时可能直接断开。服务停机主动终止会话并等待其退出，发送预算等待不会阻止数据库释放。

浏览器 `Origin` 与 HTTP 共用 `--http-cors-origin` 的显式允许列表，默认拒绝带 Origin 的浏览器连接；无 Origin 的本地程序可连接。仅在明确需要时设置允许的完整 origin。这里没有额外的 RPC 身份认证或公网 TLS 终止；默认地址保持本机。

CLI 可调整：`--ws-max-connections`、`--ws-max-subscriptions`（每连接）、`--ws-max-total-subscriptions`、`--ws-queue-messages`、`--ws-queue-bytes`、`--ws-send-timeout-seconds`。例如保留默认其他参数，仅收紧连接数：

```bash
qtsos run --chain-dir <local-chain-dir> --genesis <local-genesis.json> \
  --node-dir <local-node-dir> --network-id 188868 \
  --p2p-listen 127.0.0.1:30303 --http-listen 127.0.0.1:8545 \
  --http-cors-origin http://localhost:3000 --ws-max-connections 16
```

这条示例没有配置静态 peer；使用独立本地 genesis，不指向现网数据。运行参数和 Rust 嵌入接口见 `qtsos run --help` 及 `qtsos_node::runtime::WebSocketConfig`。这套机制只负责实时通知与有界资源使用，不改变共识规则、交易编码或数据库 schema。

## 本地验证

2026-11-28 完整工作区 release/all-features 回归90项通过，新增 WebSocket 集成测试8项通过；代码整理后再运行这8项及严格Clippy、格式检查。另用最终默认构建的可执行文件和 Node.js 原生 WebSocket 客户端完成7项CLI冒烟检查。报告及原始日志见 [验收结果](test-results/websocket-validation.json)、[工作区日志](test-results/websocket-workspace.log)、[最终订阅复验](test-results/websocket-final.log)。

订阅测试使用链188868、临时独立数据库和回环随机端口。覆盖真实 QBFT 提交、合约 LOG/REVERT、本地 P2P 同步及交易传播、地址/topic 过滤、重复提交、取消与连接归属、批量和错误请求、Origin、连接/订阅配额、慢读超时、心跳、输入/输出上限及停机后数据库重开。CLI 工具自行创建临时节点，结束停止并删除数据，不需要启动已有测试网：

```bash
# Rust 集成测试；Cargo 缓存齐全时可增加 --offline
cargo test -p qtsos-node --test websocket --release --locked
# Node.js >= 22；传入公开的本地测试链188868 genesis，勿使用现网 genesis
node tools/interop/websocket_smoke.mjs target/debug/qtsos <local-genesis-188868.json>
```

本阶段不连接现网，也没有进行公网负载或长期运行验收。
