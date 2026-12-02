# QTSOS

QTSOS 是独立的 Rust 区块链客户端项目，目标是通过网络同步现有 Besu 节点，用自有存储和执行流程验证同一条链，成熟后逐台接替现有五个验证节点，并推进多共识、抗量子认证与公链建设。项目定义见 [CONTEXT](CONTEXT.md)，架构决定见 [ADR](docs/adr/0001-independent-client.zh-CN.md)。

当前版本为 **0.5.0 隔离验证者开发版**：已有原生RLPx/eth-68、自有数据库和London完整执行，并增加本地加密地址创建/导入、离线交易签名/显式提交，以及主动QBFT提案、Prepare/Commit、换轮、持久化签名日志和本地投票管理，见 [0.5使用与验收](docs/active-qbft-wallet.zh-CN.md)。新增交易池同步WAL及恢复，已在隔离链完成五个Besu逐台替换为五个QTSOS、回退后重接管、持续交易差分及故障恢复，见[接管验收](docs/local-takeover.zh-CN.md)。按用户要求，现网同步保持停止，本机现网数据库已删除；现网五台服务器未改动。长期运行、生产接管与安全评估尚未完成，抗量子算法仍未实现。

## 代码仓库与恢复

客户端源码保存在 [QTSCHAIN/QTSOS](https://github.com/QTSCHAIN/QTSOS)。克隆、更新、提交和恢复指定快照的方法见 [Git 工作流程](docs/git-workflow.zh-CN.md)。

链对外简称 **QTS Chain**，全称 **QUANTUMFLUX SHIELD**。浏览器仍在本地改造，暂不纳入此仓库。

## 已实现

| 模块 | 能力 |
|---|---|
| `qtsos-chain` | 自有数据库 schema、创世状态初始化、链身份固定、账户/代码/storage、区块和规范收据保存 |
| 区块执行 | REVM London，legacy/type-1/type-2 签名、链ID、nonce、余额、费用、内在gas和剩余区块gas校验 |
| 执行结果 | 逐笔执行，处理合约创建/调用/回滚、日志、storage及自毁；核对gasUsed、logsBloom、receiptsRoot和stateRoot |
| 提交与恢复 | 区块、状态、收据、链头、验证者快照在同一RocksDB WriteBatch提交，启用同步WAL；重启使用本地原子检查点，显式audit可重验全部证书并独立复算状态根 |
| `qtsos-protocol` | 有界RLP、London header、交易编码、QBFT提交签名/成员/quorum、投票与epoch |
| `qtsos sync` | 从RPC取得原始区块，经过相同执行校验再写入自有数据库，支持重启接续和有界持续跟随 |
| 原生P2P | RLPx加密握手、Hello、eth/68 Status与forkID、静态enode直连/入站、批量头/体下载及区块/交易传播；可向Besu提供头、体和收据 |
| 交易池 | 签名与状态准入、nonce连续/排队、余额预留、双fee cap涨价替换、大小/数量/时效限制、同步WAL持久化与重启重验 |
| HTTP / WebSocket JSON-RPC | 链/账户/交易/收据/日志查询、只读call、gas估算、feeHistory、原始交易提交及pool/node状态；WebSocket 三类实时订阅、取消及慢连接限制 |
| 接管预检与观测 | `doctor` / `qtsos_preflight` 核对链身份、规则、检查点和验证者阶段；三类健康状态及Prometheus运行指标 |
| 本地钱包/交易命令 | wallet new/import/address；V3加密keystore，legacy/type-1/type-2离线签名，tx send显式提交 |
| 主动QBFT与投票 | 显式启用验证者；istanbul/100、提案/Prepare/Commit、换轮/最高prepared证明、同步WAL防双签记录、持久化本地投票和验证者查询 |
| 可选 `besu-import` | BONSAI v3只读查询与迁移研究工具；默认构建不依赖 `besu-storage` |

“自有数据库”指QTSOS自己的schema、状态组织和提交规则，底层复用RocksDB。正常运行无需Besu数据目录。当前采用磁盘MPT、按需读取账户/代码/slot、本块overlay和增量状态根；RocksDB缓存有界。支持可选当前状态修剪；公开负载和完整容量验收仍未完成。

五个Besu逐台由五个QTSOS接管的本地验收工具、交易池日志及复现步骤见[本地接管验收](docs/local-takeover.zh-CN.md)。此流程只使用独立链188868和公开测试密钥，结束后停止测试进程。

验证者还可使用[独立签名器](docs/independent-signer.zh-CN.md)：验证者私钥和RLPx静态ECDH运算由单独进程持有，节点通过私有Unix socket接入；共享签名权威的实例使用持久epoch接管，配合独立保留的锚点防止旧日志/备份降低防双签高水位。`signer init/serve/status/handover/backup/restore`提供生命周期命令。本轮仅本地验证，不提供硬件防回滚或分布式高可用保证。

## 构建与检查

本机工具链为Rust 1.91.1 / macOS arm64。Linux需在Linux重新构建。依赖固定在Cargo.lock；原生RocksDB编译需要C/C++编译器、Clang/libclang、CMake及pkg-config。macOS若找不到libclang，可设置 `LIBCLANG_PATH="$(brew --prefix llvm)/lib"`。

```sh
cargo build -p qtsos-node --release --locked
cargo check -p qtsos-node --no-default-features --locked
cargo test --workspace --all-features --release --locked
cargo test --manifest-path vendor/reth-ecies/Cargo.toml --locked
cargo clippy --workspace --all-targets --all-features --release --locked -- -D warnings
cargo fmt --all --check
./target/release/qtsos --help
./target/release/qtsos capabilities
```

测试中的本机HTTP服务需要允许回环监听。GitHub CI配置已添加，本轮未在远端执行。

磁盘紧张时使用 `cargo build -p qtsos-node --release --locked` 和 `target/release/qtsos`，避免同时保存两套大型编译缓存。本轮验收使用release构建；本机 `target/debug/qtsos` 兼容路径也复制了相同可执行文件，未重建debug缓存。

## 运行原生节点与RPC

将 `QTSOS_PEER` 环境变量设为实际的 `enode://公钥@主机:TCP端口`。`network-id`是P2P网络标识；当前链提供值为88868。

```sh
./target/release/qtsos run \
  --genesis configs/chain-88868.genesis.json \
  --chain-dir .local/qtsos-chain --node-dir .local/qtsos-network \
  --network-id 88868 --peer "$QTSOS_PEER"
```

`run`直接通过RLPx/eth-68交换数据，不需要上游RPC地址。每批最多512个区块头、128个区块体；收到的数据仍经完整执行与原子提交，缺体前缀响应按顺序接续。自身也服务其他节点的区块请求，并传播交易和合并后的区块哈希公告。

默认P2P监听 `127.0.0.1:30303`，HTTP监听 `127.0.0.1:8545`。可分别用 `--p2p-listen`、`--http-listen`指定地址，例如在服务器上使用 `0.0.0.0:8545`。跨机器连接时需要实际可达的主机地址。重复 `--peer` 配置多个静态节点，默认最多8个连接；当前不提供UDP发现、自动NAT或公网地址探测。

默认不接受跨域浏览器Origin。要连接DApp，显式指定 `--http-cors-origin https://你的域名`；可重复配置。HTTP交易接口只接收已签原始交易，不托管/解锁用户钱包。主动验证者及本地投票管理均须显式启用，投票管理只允许loopback监听，见 [验证者启动](docs/active-qbft-wallet.zh-CN.md)。

```sh
curl -sS http://127.0.0.1:8545 -H 'Content-Type: application/json' \
  --data '{"jsonrpc":"2.0","id":1,"method":"qtsos_status","params":[]}'
curl -sS http://127.0.0.1:8545 -H 'Content-Type: application/json' \
  --data '{"jsonrpc":"2.0","id":1,"method":"eth_blockNumber","params":[]}'
```

`--max-sync-blocks N`限制本次新增执行块数，适合首次限量联调；省略则持续追赶。`--run-seconds N`用于有时限的诊断。Ctrl-C/SIGTERM会停止服务并等待在途工作释放数据库。普通节点P2P身份保存在 `--node-dir/p2p-key`，首次用系统随机数生成，Unix权限0600，重启沿用。验证者模式使用显式指定的加密keystore公钥作为RLPx身份。链目录和网络身份目录应分开。

HTTP服务与P2P同步共用同一个内存状态，查询看到已提交的完整高度。节点运行时使用RPC查询；CLI `status/account` 会取得数据库写锁，应在运行进程退出后使用。接口、资源限额及pending语义见 [网络/交易池/RPC说明](docs/qtsos-network-rpc.zh-CN.md)。

WebSocket 共用 HTTP 监听端口：`ws://127.0.0.1:8545/`（也支持 `/ws`）。支持 `eth_subscribe` 的 `newHeads`、`logs`、`newPendingTransactions` 和 `eth_unsubscribe`。区块/日志在执行验证并提交后通知，交易在持久化准入后通知。连接断开后重新订阅并通过普通 RPC 补齐历史。浏览器连接须显式设置 `--http-cors-origin`，连接数、订阅数、发送队列和写入时限可通过 `--ws-*` 参数调整，见[WebSocket 订阅与资源限制](docs/websocket-subscriptions.zh-CN.md)。

健康与指标共用RPC端口：`GET /health/live`、`GET /health/ready`（或`/health`）、`GET /metrics`。JSON-RPC提供 `qtsos_health` 和 `qtsos_preflight`；`qtsos doctor --help`查看接管预检参数。预检核对指定参考检查点和genesis中的运行规则，区分普通预同步与实际验证者阶段；它不授予签名权，也不证明旧Besu进程已经退出。详细语义、退出码与本地示例见[网络/RPC说明](docs/qtsos-network-rpc.zh-CN.md)。

## v1库升级与历史验证

0.4默认写 `QTSOS_CHAIN v2`；已有v1库需先退出原节点，再显式迁移：

```sh
./target/release/qtsos migrate --genesis configs/chain-88868.genesis.json \
  --chain-dir .local/qtsos-chain --backup-dir .local/qtsos-chain-v1-backup
./target/release/qtsos audit --genesis configs/chain-88868.genesis.json \
  --chain-dir .local/qtsos-chain
```

备份目录必须尚不存在且位于源chain目录外。升级保留区块、资产和链头；旧二进制只能使用v1备份。普通启动信任本地原子验证者检查点并按需校验Trie/代码哈希；显式audit扫描全部历史证书和当前完整状态。详见 [存储说明](docs/qtsos-database-execution.zh-CN.md)。

全历史同步与可断点RPC差分见 [验证工具](tools/verify/README.md)。同步工具保留4 GiB磁盘余量，以捕获的peer头作为固定目标；达到该目标不代表RPC差分或验证者接管已经通过。

## 初始化QTSOS自己的数据库

正式联调使用实际的完整原始genesis文件。仓库配置转录自用户提供的chainId 88868配置；已在现网P2P握手中核对创世哈希，并验证其后的首3块。保持原始字段位置：提供文件的 `config.baseFeePerGas` 不会作为Besu顶层创世基础费；固定版本解析规则下顶层缺省值为1 Gwei。不要为通过校验移动字段或生成另一条链。

```sh
./target/release/qtsos init \
  --genesis configs/chain-88868.genesis.json --chain-dir .local/qtsos-chain
./target/release/qtsos status \
  --genesis configs/chain-88868.genesis.json --chain-dir .local/qtsos-chain
./target/release/qtsos account \
  --genesis configs/chain-88868.genesis.json --chain-dir .local/qtsos-chain \
  --address 0x37116841F6dC2a91a1434662dc674B60d8028888
./target/release/qtsos storage \
  --genesis configs/chain-88868.genesis.json --chain-dir .local/qtsos-chain \
  --address 0x0000000000000000000000000000000000000011 --slot 0x0
```

`init` 可重复运行，不重置已有链。`status`及查询命令要求数据库已经存在。链ID、创世块及执行/共识配置不一致会被拒绝。目标目录应为空或为已有QTSOS目录；程序拒绝在已识别的Besu/RocksDB源目录内初始化。

```text
qtsos-chain/
  chain.db/       # QTSOS_CHAIN v2；含MPT、代码、区块、收据、链头和验证者快照
```

格式、恢复流程和当前容量限制见 [数据库与执行说明](docs/qtsos-database-execution.zh-CN.md)。

## 从Besu节点同步并执行

当前通道需要 `eth_chainId`、`eth_blockNumber` 和 `debug_getRawBlock`。RPC应为受信任或本地转发入口；无需公开DEBUG接口，也无需先更改五个现网验证者。RPC地址尚未提供时可继续本地开发。

```sh
./target/release/qtsos sync \
  --genesis configs/chain-88868.genesis.json \
  --chain-dir .local/qtsos-chain \
  --rpc http://127.0.0.1:8545 --max-blocks 100
```

`127.0.0.1:8545`仅是地址示例。`sync`会先检查远端链ID和创世块，再打开/初始化本地库。从创世状态开始执行到目标高度，重新运行会接续；加 `--follow` 可持续轮询，加 `--to` 限制目标高度。`--max-blocks`始终限制本次新增区块数量，包括follow模式。RPC超时默认15秒，响应上限默认256 MiB。

每个新块均走：父块和QBFT校验 → 交易根 → 签名与交易授权 → REVM逐笔执行 → gas、日志bloom、收据根、状态根校验 → 同步WAL原子提交。校验失败时本块不写入，保留最后一个通过执行校验的高度。与本地已确认链头冲突或落后的RPC不会触发回滚。

```sh
./target/release/qtsos block \
  --genesis configs/chain-88868.genesis.json --chain-dir .local/qtsos-chain --number 1
./target/release/qtsos receipts \
  --genesis configs/chain-88868.genesis.json --chain-dir .local/qtsos-chain --number 1
./target/release/qtsos import-block \
  --genesis configs/chain-88868.genesis.json --chain-dir .local/qtsos-chain --file /path/to/block.rlp
```

`receipts`返回规范共识收据封装；type-1/type-2保留类型前缀。`import-block`与网络同步共用同一个校验/执行/提交入口。

旧命令 `sync-rpc --archive ...`仍保留为原始块研究归档器；其输出 `execution_verified:false`，不会推进QTSOS状态。完整执行请使用 `sync --chain-dir ...`。两条路径的验证范围明确分开。

## 支持范围及未完成工作

当前执行profile为Berlin/London从0启用、QBFT区块头验证者、零区块奖励、空ommers，以及legacy/type-1/type-2交易。EVM COINBASE使用配置的mining beneficiary，区块头coinbase仍为提案者。未实现合约验证者、transitions、自定义插件、非零区块奖励、非空ommers及Shanghai之后分叉；未知profile明确拒绝。

0.4已改为磁盘MPT、本块overlay、slot增量修改及本地检查点启动。当前没有公开RPC历史状态查询、外部快照导入或性能容量承诺；全状态导出/审计仍会临时物化全部状态。大块和RLP资源上限属于本地处理限制，可能导致停止，不应冒充新的链规则。

原生P2P、交易池、HTTP服务，以及显式启用的主动QBFT提案/投票/换轮、加密签名器与本地防双签日志均已有实现。已通过2个QTSOS+3个Besu的隔离五验证者测试；实际五台服务器接管、完整现网历史、长期运行和公开负载验收尚未完成。

## 多共识与抗量子

客户端名称为QTSOS，现有协议引擎为QTSOS QBFT兼容引擎。`ConsensusVerifier`与认证策略分开，当前仅有QBFT。未来规则按版本和高度确定，同一高度不使用多个引擎OR接受。

`PostQuantumVerifier`及混合认证接口已预留，具体算法尚未接入。未实现的强制PQ策略明确失败。后续保留原ECDSA输入及签名，追加绑定的PQ证明，覆盖共识和用户资产，分阶段激活；接口存在不代表已经抗量子。

“防AI破解”不作安全承诺。当前实际措施包括有界RLP与输入、RPC超时/限额及身份检查、关闭重定向、签名和成员校验、链身份固定、源目录保护和执行结果验证。共识判定不调用LLM或执行网络返回脚本。完整安全评估尚未完成。

## 可选BONSAI迁移工具

BONSAI读取为独立的可选路径，不是开发前置条件，也不属于QTSOS正常节点同步流程。0.1版的旧库查询命令已改为 `besu-*` 前缀，并需显式构建：

```sh
cargo build -p qtsos-node --features besu-import --locked
./target/release/qtsos besu-inspect --data /path/to/offline-besu-data
./target/release/qtsos besu-account --data /path/to/offline-besu-data \
  --address 0x37116841F6dC2a91a1434662dc674B60d8028888
./target/release/qtsos besu-verify-data --data /path/to/offline-besu-data \
  --genesis configs/chain-88868.genesis.json --bodies
```

其余命令为 `besu-block`、`besu-storage`、`besu-receipts-raw`、`besu-call`。只读原库要求完整一致副本；不迁移metadata、不读取私钥、不写回源data。它不提供任意旧状态回滚，磁盘原始收据也不是标准RPC收据。

## 验证证据

统一接管预检、健康检查和运行指标见[接口说明](docs/qtsos-network-rpc.zh-CN.md)及[本地验收报告](docs/test-results/health-validation.json)：完整工作区95项、最终诊断5项、原生WebSocket冒烟7项通过；固定最新构建完成独立签名模式14阶段逐台接管、12次预检、41份健康/指标核对和独立Besu的0–132块/101笔收据差分，测试服务已停止。

从创世离线重执行使用 `qtsos replay`，读取 Besu RLP 导出文件并建立全新 QTSOS 数据库，必须指定完整目标高度与哈希。它会重新执行全部交易，区别于证书/收据/当前状态审计；原链规则、大交易、大区块、Gas、合约大小和真实第30000块epoch的本地Besu差分复现见[离线历史说明](docs/offline-history-replay.zh-CN.md)。

WebSocket 实时订阅的本地验收见[订阅说明](docs/websocket-subscriptions.zh-CN.md)和[结果报告](docs/test-results/websocket-validation.json)：完整工作区90项、最终订阅复验8项、实际可执行文件的CLI冒烟7项检查通过，测试服务已关闭。

- Ethereum官方London参考向量13例：legacy/访问列表/1559、合约创建、存储写入与清零、回滚、自毁和日志。直接核对官方gas、bloom、收据根及完整post state；参考PoW奖励仅在测试中处理，QBFT不发行该奖励。
- 上述参考状态转换适配QBFT证书后，经QTSOS数据库真实提交和重启恢复再次核对。
- 三种交易连续执行、nonce/余额/费用/gas无效输入、整块失败回滚、BLOCKHASH、状态篡改检测及不运行析构的进程退出恢复。
- 本机HTTP与原生RLPx双节点端到端同步、断点接续、错误网络/请求ID/证书/执行根及已确认链冲突拒绝。
- 官方Besu26.2.0 → QTSOS → 第二个Besu的隔离网络，三方共同高度1109的哈希/根一致；四笔legacy/type-1/type-2交易及两条合约日志逐字段一致。
- 用户提供的现网静态peer限量同步第1–3块，未发送交易或参与验证者签名。
- 固定来源Reth传输的6项原始ECIES/EIP-8/握手测试。
- 既有QBFT官方codec、投票/epoch、BONSAI原生样本及Java跨语言创世/读取验证。

向量来源、提交和SHA-256保存在 [London参考文件](tests/fixtures/london-execution-reference.json)，Ethereum测试数据的MIT许可保留在 `tests/fixtures/licenses/`。验证记录见 [本机双向Besu报告](docs/test-results/besu-26.2.0-local-v03.json) 与 [现网三块报告](docs/test-results/chain-88868-native-v03.json)。这些样本不替代全历史差分、性能评估或混合验证者测试。实际发布门槛见 [开发状态](docs/development-status.zh-CN.md)。

项目采用Apache-2.0，上游依据和测试数据归属见 [NOTICE](NOTICE)。

大交易及主动QBFT大块传输的配置、Besu默认10 MiB ETH预算、扩大容量的本地profile以及慢peer保护见[说明](docs/large-transport.zh-CN.md)。支持以交易哈希公告按尺寸分批取回大交易，独立帧期限、有界收发处理和共识/广播缓存预算；这些节点资源策略不修改原链执行规则。
