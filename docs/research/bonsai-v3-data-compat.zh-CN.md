# 直接复用 Besu 26.2.0 / BONSAI v3 data 的 Rust 客户端方案

核查日期：2026-11-27。本文研究的是 Rust 程序直接解释现有 Besu 物理数据，而不是以 RPC 代理、重新同步或全量转换到 Reth 数据库替代这一要求。当前仅完成固定版本源码核查，尚未取得服务器数据库副本、打开真实 RocksDB、构建 reader 或验证读写互操作。

实现进展：本文上句记录的是源码研究阶段；后续已建立QTSOS只读原型，并完成本地原生RocksDB及Java9.7.3合成样本读取，尚未验证服务器data。当前实现和未完成门槛见 [开发状态](../development-status.zh-CN.md)。

## 1. 用户提供的现网证据

- 用户确认客户端仍为 Besu 26.2.0，data 在服务器。
- 用户补充现网有5台服务器、5个验证节点，拟让Rust客户端先同步原链并验证互操作，再逐台接替。数量来自用户说明，尚未通过现网RPC查询核实。
- 数据库元数据为 `{"v2":{"format":"BONSAI","version":3}}`。
- 截图显示 data 根目录有 `database/`、`caches/`、`uploads/`、`DATABASE_METADATA.json`、`VERSION_METADATA.json`、`static-nodes.json`、`besu.networks`、`besu.ports`。
- 目前没有 `database/` 内部清单、列族列表、OPTIONS、SST/WAL/blob 文件或一致数据副本，也没有现网 RPC 对照结果。
- 既有目标保留：QBFT、chainId 88868、兼容现有账本及验证节点，并为后续混合抗量子认证和公链开放留出模块。

首个存储适配目标因此固定为 **Besu 26.2.0 的 BONSAI v3**。metadata 的 `v2` 是 JSON 结构版本；内部 `version:3` 是该 format 的存储版本，不能把它们理解成两个冲突的 Besu 软件版本。

截图中的 `database/` 是要核查的数据库目录。配套配置和版本元数据也要保留，但仅复制 `static-nodes.json` 或缓存不等于复用账本。`uploads/` 的部署用途未查明，不据名称把它认定为 Besu 核心存储或可删除数据。

## 2. 固定源码及已确定的版本语义

Besu 官方标签 26.2.0 已解析到 commit：

```text
e5e9ae21fb0655be1770cb69f68961a68f27d254
```

源码中的 `BaseVersionedStorageFormat` 将 BONSAI v3 定义为带独立变量分段并使用收据压缩的格式。Rust reader 必须支持其实际收据编码，不能因执行分叉停在 London 就假定磁盘收据仍采用早期布局。该版本还保留旧格式及 X_BONSAI_ARCHIVE 定义，但它们不自动纳入首版支持范围。[固定存储版本枚举](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/plugins/rocksdb/src/main/java/org/hyperledger/besu/plugin/services/storage/rocksdb/configuration/BaseVersionedStorageFormat.java)

`DATABASE_METADATA.json` 描述 format 与数据库版本。`VERSION_METADATA.json` 则记录 Besu 软件版本并参与启动版本兼容检查，二者均须采集，不能用其中一个代替另一个。[数据库元数据](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/plugins/rocksdb/src/main/java/org/hyperledger/besu/plugin/services/storage/rocksdb/configuration/DatabaseMetadata.java)、[软件版本元数据](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/core/VersionMetadata.java)

## 3. 结论及建议路线

**技术上可以实现直接读取，但不是现成 REVM/Reth 的配置能力。必须实现一个了解 Besu 原生 schema 的存储模块。** 现有公开源码足以确定首批解码与访问规则；真实数据完整性、RocksDB 打开兼容和历史覆盖范围仍要用服务器一致副本验证。

建议先开发共享模块 `qtsos-storage-import`，接上 REVM 完成当前状态执行，再按需要复用 Reth 的网络、交易池和 RPC 模块。若决定采用 Reth 作为节点框架，也应复用同一个 Besu reader；不建议先把 Besu 数据硬映射到所有 Reth typed tables。

```text
现有 Besu data / 一致副本
  ├─ metadata、真实 RocksDB 列族及编码
  └─ qtsos-storage-import
       ├─ ChainReader：区块、canonical 映射、交易、收据
       ├─ StateView：账户、代码、storage、Trie、可用历史
       ├─ REVM adapter：窄状态接口及隔离执行
       └─ 可选 Reth provider：按消费模块逐项适配

完整客户端还需：QBFT 驱动、P2P、同步、交易池、RPC、持久化恢复
```

这里的 `qtsos-storage-import` 应是负责格式、状态视图和一致性的深模块；调用方不应自行拼接列族和前缀。对外区分已证明不存在、数据库损坏、状态不可用、历史已裁剪和不支持格式，不能把全部缺失都转成余额零或空代码。

## 4. 必须区分的三个验收等级

| 等级 | 运行行为 | 是否满足直接读旧 data | 原版 Besu 能否接回新增数据 |
|---|---|---|---|
| D0 直接只读 | Rust 在一致副本上直接读 Besu 原文件 | 是，作为第一项验收 | 原文件不被改写 |
| D1 旧库基础层加新覆盖层 | 原库不可变，新增块和状态写独立库，运行时合并 | 是，但要验证合并视图 | 不自动支持；Besu 不认识新覆盖层 |
| D2 继续写 Besu 原格式 | Rust 更新相同 schema、索引、TrieLog 与提交状态 | 是，且可追求目录层双向替换 | 必须经 Rust 写入后由原版 Besu 重新打开验证 |

本轮用户明确的是“能读取当前 Besu data”。D0 必须完成；D1 可以减少原库修改，但不能标成双向替换；若要求 Java Besu 与 Rust 客户端可以轮流接管同一目录，则 D2 是额外硬门槛。两个主写进程不能同时操作同一原库。

把原数据转换到 Reth 新库可以是诊断、索引或可选迁移工具，但默认运行时已不再直接读原 data，不能作为这次主方案的替代答案。

## 5. 物理读取要实现的格式

### 5.1 RocksDB 层

Besu 使用原生列族 ID 字节，不是 `BLOCKCHAIN`、`ACCOUNT_INFO_STATE` 等可读枚举名称。RocksDB 的 ColumnFamilyDescriptor 实际采用 `segment.getId()`。reader 应先列出真实列族并以十六进制记录 ID，检查必需分段，再使用正确的 descriptor 打开；不得把 Java 枚举名字当成列族名称。[列族定义](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/storage/keyvalue/KeyValueSegmentIdentifier.java)、[RocksDB 列族创建](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/plugins/rocksdb/src/main/java/org/hyperledger/besu/plugin/services/storage/rocksdb/segmented/RocksDBColumnarKeyValueStorage.java)

核心分段的 ID 如下；实际目录可能还含保留、同步或裁剪相关列族，需要枚举而非删除：

| 分段 | 列族 ID 原始字节 | 主要用途 |
|---|---|---|
| BLOCKCHAIN | `01` | 区块、canonical 索引、收据与交易位置 |
| ACCOUNT_INFO_STATE | `06` | Bonsai flat 账户 |
| CODE_STORAGE | `07` | 合约字节码 |
| ACCOUNT_STORAGE_STORAGE | `08` | Bonsai flat storage |
| TRIE_BRANCH_STORAGE | `09` | 按路径存放的 Trie 节点、世界状态指针及模式标识 |
| TRIE_LOG_STORAGE | `0a` | TrieLog，按区块标识读取 |
| VARIABLES | `0b` | chain head、fork heads、safe/finalized 等变量 |

还要核对实际 RocksDB 版本、表格式、比较器、压缩和 blob 支持。固定源码使用 LZ4，并对部分静态分段配置 BlobDB；不能只保留 SST 而漏掉被引用的其他文件。Rust 绑定与其 C++ RocksDB 依赖须固定版本并验证，不能凭“都是 RocksDB”宣称兼容。

### 5.2 链数据

BLOCKCHAIN 列族内还使用键前缀；它们与上表列族 ID 是两层不同概念：

| 内容 | 键形式 |
|---|---|
| 区块头 | `02 || blockHash` |
| 区块体 | `03 || blockHash` |
| 收据列表 | `04 || blockHash` |
| canonical block number -> hash | `05 || UInt256(blockNumber)`，区块号为32字节大端 |
| total difficulty | `06 || blockHash` |
| 交易位置 | `07 || transactionHash` |
| block access list | `08 || blockHash`，目标链是否实际使用另查 |

VALUES、区块体包装、交易位置和收据都应按固定 Besu 解码器处理，不能把整条键值当作完整区块 RLP。[链数据读写实现](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/storage/keyvalue/KeyValueStoragePrefixedKeyBlockchainStorage.java)

VARIABLES 中的 `chainHeadHash` 等使用 UTF-8 键，不能只从旧 BLOCKCHAIN 变量前缀推断当前链头。旧格式变量迁移与不一致检测也需要明确支持或拒绝。[变量键](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/chain/VariablesStorage.java)、[变量存储](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/storage/keyvalue/VariablesKeyValueStorage.java)

v3 使用收据压缩，但版本升级不代表所有旧收据都已被重写；实际 decoder 同时识别不同收据变体，必要时从日志重建 bloom，且有 Besu 可选 revert reason。存储编码不是直接用来计算链上 receiptsRoot 的编码，应先解码再按共识规范重建和核对。[固定收据 decoder](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/core/encoding/receipt/TransactionReceiptDecoder.java)

### 5.3 QBFT 区块哈希

这是不能直接套普通 Ethereum header 实现的地方。Besu 的 BftBlockHashing 在计算链上块标识时使用去掉 commit seals 并将 round 归零的 extraData 编码；计算 committed-seal 摘要使用另一种处理。Rust/Alloy/Reth 若默认对包含完整 extraData 的 header RLP 求哈希，可能得到不同标识。

reader 必须分别实现并测试 on-chain block hash、commit signing digest 和原始 header 编码，不能将数据库已存的 hash 直接当作“哈希重算已验证”。[BFT 哈希实现](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/BftBlockHashing.java)、[BFT Header Functions](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/BftBlockHeaderFunctions.java)

### 5.4 Bonsai 状态

已核实的访问形式：

- 账户键为 account hash；普通账户值采用 nonce、balance、storageRoot、codeHash 的 RLP 结构，需保留具体 decoder 对特殊值的处理。
- flat storage 键为 `accountHash || slotHash`。
- account trie 节点按 location 取；storage trie 节点按 `accountHash || location` 取，再校验节点内容的哈希。
- TRIE_BRANCH_STORAGE 中还有 `worldRoot`、`worldBlockHash`、`worldBlockNumber` 与 `flatDbStatus` 等特殊键，不能把全部键当作普通 Trie 路径。
- 当前世界状态必须锚定到其记录的 worldBlockHash 和 root，核对对应 header；链数据 head 不一定等于已经完整落盘的世界状态位置。

[Bonsai 存储](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/trie/pathbased/bonsai/storage/BonsaiWorldStateKeyValueStorage.java)、[路径状态元数据](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/trie/pathbased/common/storage/PathBasedWorldStateKeyValueStorage.java)、[账户编码](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/trie/common/PmtStateTrieAccountValue.java)

两个子模式仍需在实际数据中探测，BONSAI v3 元数据没有把它们全部表达出来：

1. **Full / Partial flat。** Partial 模式下 flat 未命中还要按正确状态根查 MPT；将未命中解释成账户不存在或 storage 为零会造成执行分叉。缺少所需 Trie 节点是状态不可用，不等于存在性证明为空。[Partial 策略](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/trie/pathbased/bonsai/storage/flat/BonsaiPartialFlatDbStrategy.java)
2. **代码键模式。** 固定版本支持按 accountHash 或 codeHash 存代码。前者取出后还校验 code hash。reader 要按已有数据识别真实策略，不应仅采用新进程默认参数。[策略探测](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/trie/pathbased/common/storage/flat/FlatDbStrategyProvider.java)、[账户键代码策略](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/trie/pathbased/common/storage/flat/AccountHashCodeStorageStrategy.java)、[代码哈希策略](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/trie/pathbased/common/storage/flat/CodeHashCodeStorageStrategy.java)

### 5.5 历史状态和裁剪

读取旧区块、读取最新账户状态、恢复任意旧高度状态是三个不同能力。Bonsai 的 flat 是当前状态；旧状态要依赖实际保留的 TrieLog、可用节点和回放/回滚机制。已裁剪的数据不能由适配层凭空恢复。若需要重建缺失历史，可另外使用保留的原始区块重放，但这只是补充能力，不代替直接读取现有 data 的验收。

## 6. 接 REVM 或 Reth 的具体差别

REVM 的核心状态读取接口范围较窄：账户、代码、storage、block hash。Bonsai 若按 accountHash 存代码，可以在读取账户时把验证过的 Bytecode 放进 AccountInfo，或者维护明确的派生 codeHash 索引。执行先进入隔离 overlay，不能让一次 eth_call 意外改写基础库。

Reth 可以提供更多节点基础模块，但其数据库、表、历史索引、static files 与提交路径属于自己的 schema。当前核查的 Reth v2.11.0 也使用 RocksDB，但其 RocksDBProvider 是配合 MDBX 的具体辅助层，不是 Besu schema 插件；该版本默认执行已迁到 evm2，不能假设直接搭配当前 REVM 无需适配。

本轮版本固定及接口逐项证据见配套研究：[Reth/REVM 集成研究](./storage-import-integration.zh-CN.md)。完整节点路线的最终投入应在 reader 与一个有限 provider 编译试验后再评估，不能仅凭泛型接口承诺默认 Reth 全部功能可直接使用。

## 7. 只读与继续写入的工程边界

第一阶段在一致副本上打开，不调用自动迁移、repair、建库或建列族。Besu 原 Java loader 并不是天然无副作用：数据库 metadata 的旧结构读取会迁移写文件；flat 模式初始化也可能写入标识。因此不能直接调用原 startup/factory 再宣称只读。

一致副本可以来自完整停机后的数据拷贝，或经原进程/受支持备份方案创建的 checkpoint。不能把运行中随意复制 SST 文件等同于一致快照；RocksDB checkpoint 可覆盖多列族的一致状态，但 Besu 外围元数据与多个数据库仍需一起定义快照边界。Secondary 是另一条专门模式，涉及 WAL、文件生命周期与 catch-up 限制，不作为首次 reader 验收捷径。[RocksDB Checkpoints](https://github.com/facebook/rocksdb/wiki/Checkpoints)、[Read-only / Secondary 限制](https://github.com/facebook/rocksdb/wiki/Read-only-and-Secondary-instances)

若实现 D2，需要完整处理：

- 账户变更、新建/删除、合约创建与删除、storage 清空和旧规则下 SELFDESTRUCT。
- flat 与 MPT 分支同时更新，重算 storageRoot、stateRoot，并维护路径布局。
- TrieLog 的前后状态编码和历史保留；固定 Bonsai Updater 先提交 TrieLog 再提交 world state，不能把它简化成随意顺序的两个 put。
- 区块、收据、canonical 映射、交易位置、变量、世界状态位置的提交顺序与中断恢复。
- 收据压缩、代码键策略、存储版本元数据及保留分段；不擅自升级格式。

SST 的排列和压缩字节不必与 Java 写出结果逐文件一致；应比较可见键值语义、链上根和原版 Besu 的重启/继续处理能力。[Bonsai 提交实现](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/trie/pathbased/bonsai/storage/BonsaiWorldStateKeyValueStorage.java)

后续 PQ 证书和新客户端索引优先放入明确的独立存储，避免未经验证就往旧 RocksDB 增加原 Besu 未知的列族。跨存储的一致性与恢复仍须另行设计；独立存储本身不提供原子提交保证。

## 8. 第一轮开源交付及验收

以下为拟开发内容，不是当前已经存在的命令或实现：

| 阶段 | 交付 | 必须通过的验证 |
|---|---|---|
| S0 存储画像 | metadata、文件/列族、模式、state/head 对齐报告 | 使用真实一致副本，首版限定 BONSAI v3；不修改源文件 |
| S1 原生只读 reader | 按高度/哈希取区块、交易、收据；按可用状态取账户、代码、storage | 与原 Besu 在同一快照高度逐项对照；RPC 只作参考，不作 reader 数据来源 |
| S2 执行适配 | REVM StateView adapter、只读调用、区块隔离执行 | 调用结果、gas、日志、状态变化及可计算根一致；正确区分缺失/裁剪/不存在 |
| S3 节点整合 | QBFT/P2P/交易池/RPC，按需要接 Reth 模块 | 从原 data 中已有状态接续同步与验证；不以全量转换作为必经步骤 |
| S4 持久化选择 | D1 overlay 或 D2 原格式 writer | 分别写清兼容承诺，完成中断恢复与切换测试 |
| S5 替换验收 | 在副本上 Java/Rust 接管演练 | D2 时 Rust 写入后 Java Besu 能打开并继续；证明之前不触碰现网写路径 |

S1 应覆盖创世、链头、普通交易块、合约部署块、失败交易收据与状态变更块，包含超出默认代码限制的实际样本（若存在）。BFT 块哈希重算必须独立核对，不能只比较从库里读出的已有键。

S2 不把当前状态当成任意旧高度的父状态。执行一个历史块需要该块父状态真实可用；若已裁剪，应明确报告，并按另外定义的重建方案取得状态。

D2 的对照试验使用同一 H 高度的两份副本：Java 和 Rust 分别处理相同后续块，比较状态根与读结果；再让 Java 重新打开 Rust 写出的副本，继续处理后续数据，并对写入步骤注入崩溃检查恢复。该阶段通过后，才可能承诺原 data 目录的双向平替。

## 9. 当前结论的证据边界

已确认：现网版本与用户提供的 BONSAI v3 metadata、data 根目录截图、固定源码的列族/键/状态/收据/版本/BFT 哈希规则，以及 Reth/REVM 接口范围。

尚未确认：真实数据库路径权限、RocksDB 文件完整性与具体选项、flat/code 模式、head/world state 对齐、保留历史范围、Rust 打开和读取能力、执行差分、写回和 Besu 接回、性能与崩溃恢复。截图与 metadata 能锁定实施目标，不能替代这些验证。

推荐立项范围：先完成 **BONSAI v3 原生只读 reader + REVM 状态适配原型**，把物理存储兼容作为可独立复现的第一项成果；随后再决定 Reth 的复用深度及 D1/D2 写入路线。

## 10. 五验证节点的逐台替换方案

用户明确的发布顺序是先让Rust客户端同步原链、验证无误后再逐台替换。建议采用这一顺序，同时保留直接读旧data的独立验收：从空库同步证明网络/执行兼容，从BONSAI v3一致副本启动证明旧存储兼容，二者不能相互代替。

Besu 26.2.0 的 `BftHelpers.calculateRequiredValidatorQuorum(N)` 使用 `ceil(2N/3)`；5个成员需要4份提交签名。单台停止时只剩恰好满足quorum的4个成员，其他成员和连接必须健康；这不是还能再损失一台的维护窗口。实际操作前核对链上集合确为5，并确认没有正在进行的成员变更。[固定quorum实现](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/BftHelpers.java#L37-L44)

建议先保持现有5个Besu验证者运行，另启动一个不在验证者集合中的Rust普通节点。它使用独立data、端口和节点身份；可在资源足够的已有服务器上运行，不必把第六个进程加入投票集合。先跟随原链并对同一块的hash、stateRoot、receiptsRoot、gas和日志做差分。

同步完成不证明主动共识兼容。正式替换前，在隔离网覆盖下列混合构成的主动提案、接收对端提案、Prepare/Commit、换轮、epoch、成员变更和重启恢复：

| 验证者构成 | 发布含义 |
|---|---|
| 5 Besu + 额外Rust普通节点 | 同步、状态与RPC影子对照；投票成员仍为5 |
| 4 Besu + 1 Rust | 首台接管 |
| 3 Besu + 2 Rust | 验证同实现相关故障风险和混合共识 |
| 2 Besu + 3 Rust | 验证Rust多数构成 |
| 1 Besu + 4 Rust | 验证最后一个旧客户端互操作 |
| 0 Besu + 5 Rust | 完成客户端替换，链规则仍保持QBFT |

每台切换：确认其余4个验证者健康、Rust待接管实例追上状态；停止旧验证实例并防止它自动重启；由Rust接管同一验证者身份；确认其既能同步也实际完成提案及提交、数据持久化与重启，再进入下一台。保持身份不变时不需要为了更换软件而先把验证者从集合移除再添加。网络可能经历提案超时或换轮，不能仅凭4/5在线承诺整个过程零延迟波动。

保留旧Besu及一致备份用于回退：若Rust已经通过D2，验证Besu能接回相同格式；若采用D1，则从旧Besu副本启动并从网络追上新增块。回退切换同样先停止当前签名实例，不运行两个同身份验证者，也不回滚已经最终提交的链历史。

客户端替换期间，所有节点继续使用同一QBFT、执行分叉和传统签名规则。多共识是软件能力，同一链同一高度仍只激活一套规则。自定义共识或强制PQ认证应作为后续单独升级，在必要节点具备实现且测试通过后于确定激活点启用。逐台替换本身不能抵消多个Rust实例被同一个实现缺陷同时影响的风险。
