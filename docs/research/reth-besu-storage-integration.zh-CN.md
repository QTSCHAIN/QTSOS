# REVM / Reth 直接读取 Besu data 的集成研究

核查日期：2026-11-27。本文把用户所说的 rvm 按 REVM 理解。当前目标是 Rust 程序直接读取已有 Besu data 的物理存储；完整历史重放、RPC 代理、只导入新区块库都不能替代这项验收。

后续开发状态：已采用REVM加独立Besu reader路线建立QTSOS原型；下文“本轮未构建”等描述对应当时的研究阶段。当前代码、测试和未完成范围见 [开发状态](../development-status.zh-CN.md)。

本轮只下载和阅读官方源码、标签元数据与文档，没有打开任何真实 Besu data，没有构建客户端或运行迁移。现网按 Besu 26.2.0 / QBFT / chainId 88868 为兼容目标；用户已提供服务器元数据 `{"v2":{"format":"BONSAI","version":3}}`，因此首版 reader 的格式范围已经确定为 **BONSAI v3**，不是待选择的 Bonsai/Forest 通用方案。尚未获得服务器路径或一致数据副本。抗量子是后续协议目标，不在本轮修改数据布局或共识规则。

## 1. 固定版本与证据

| 项目 | 本次固定版本 | 固定 commit |
|---|---|---|
| Reth | v2.11.0，官方 latest 页面本轮返回该版本 | `b9abbcc1b982755baa9021e6874e2e58936ca65f` |
| REVM | v120 / revm 43.0.3，官方 latest 页面本轮返回该版本 | `6b2e655b91f21c3a21770bed78def5b379ed1d17` |

Reth 是 annotated tag；已用官方 GitHub API 解析 tag object 到上述 commit。REVM 标签直接指向 commit。这里的 latest 是核查日观察，不是将来可依赖的版本约束。[Reth v2.11.0](https://github.com/paradigmxyz/reth/releases/tag/v2.11.0)、[Reth tag object](https://api.github.com/repos/paradigmxyz/reth/git/tags/5aa1de6209144cf839a7bbf1a3b40e4664685bff)、[REVM v120](https://github.com/bluealloy/revm/releases/tag/v120)

关键变化：Reth v2.11.0 的 Ethereum 区块执行已经迁到 `evm2::block`；其 Cargo.toml 固定 evm2 commit `66687c18b34d3bdbb899f5eb7605070615c03475`。不能把“最新 Reth”默认描述为“REVM 的现成整节点封装”。若要求 REVM 引擎，需独立验证执行接口、状态类型和依赖转换，或者另行评估较早的 Reth 版本；本轮没有核实旧版本选型。[固定 Cargo.toml](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/Cargo.toml#L436-L439)

## 2. 直接读旧 data 应分成三个明确等级

| 等级 | 运行行为 | 能证明什么 |
|---|---|---|
| D0：直接只读 | 在一致的 Besu data 副本上直接读原 RocksDB/元数据；不先转换成 Reth 库 | Rust reader 理解现有存储格式 |
| D1：旧库作基础层 | 旧 data 保持不可变，历史与未修改状态仍直接读旧库；新增状态和区块写到独立层 | 不需要全量转换即可继续使用旧数据；新增层必须与旧层形成一致视图 |
| D2：原格式继续读写 | Rust 继续更新 Besu 原格式 data，并能让原版 Besu 从 Rust 写入后的链头恢复 | 才能承诺 data 目录层面的双向替换 |

D1 是可以讨论的实施路径，不能标成 D2。若用户要求 Rust 和 Java Besu 轮流打开同一个 data 并继续出块，应把 D2 列为硬性目标，完整实现 Besu 写入、提交、日志、恢复及元数据语义。也不能让两个主写进程同时操作同一库。

## 3. Reth 能配置成读取 Besu RocksDB 吗

结论：本次检查的 Reth v2.11.0 未发现可把 Besu data 作为原生数据库打开并解释的配置。它确实使用 RocksDB，但“存在 RocksDB 支持”不能推出“兼容 Besu schema”。这是固定源码所支持的范围判断，不是关于所有未来版本的断言。

### 3.1 RocksDBProvider 是具体的 Reth 辅助层

源码将 `RocksDBProvider` 定义为主 MDBX 之外的辅助存储；默认注册交易哈希编号、账户历史、存储历史与 block access list 等 Reth 表。读取时使用 Reth Table 的名字、键编码与值解码。[固定 RocksDBProvider](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/provider/src/providers/rocksdb/provider.rs#L330-L345)、[辅助层定义](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/provider/src/providers/rocksdb/provider.rs#L517-L537)、[读取逻辑](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/provider/src/providers/rocksdb/provider.rs#L985-L1004)

`with_rocksdb_provider` 接收的是这个具体类型的句柄，作用是注入已创建的 Reth RocksDB provider；它不是任意第三方链存储适配器的注册点。`with_database` 的数据库泛型也仍受 Reth typed table/transaction 契约约束。[固定 NodeBuilder](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/node/builder/src/builder/mod.rs#L231-L242)

### 3.2 数据库与表接口包含客户端 schema

Reth 的 Database 接口要求事务类型；DbTx 除读取还要求有序游标与重复排序游标。表声明使用自己的键值类型，例如区块号到 canonical hash、区块体交易编号范围、账户/存储状态、历史索引、changesets 和 trie 分支。实现一个 raw key/value getter 并不足以满足这些语义。[Database 接口](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/db-api/src/database.rs#L5-L23)、[事务接口](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/db-api/src/transaction.rs#L21-L50)、[固定表定义](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/db-api/src/tables/mod.rs#L310-L507)

注：Database 源码注释使用了 sealed 描述，但已查 trait 声明没有显式私有 supertrait。本文不把该注释当成“第三方一定无法实现”的编译证据；本轮没有做外部实现编译试验。真正已确认的约束是接口和 schema 范围。

### 3.3 默认 Provider 并非只依赖一个替换后的 KV 库

DatabaseProvider 同时持有主事务、StaticFileProvider、RocksDBProvider、storage settings 和 overlay。提交路径协调 static files、RocksDB 批次和主事务。直接替换某个句柄不会自动替换这些持久化边界。[Provider 字段](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/provider/src/providers/database/provider.rs#L202-L242)、[提交路径](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/provider/src/providers/database/provider.rs#L4092-L4128)

默认只读 builder 仍打开 Reth MDBX、static files 和其 RocksDB，路径约定为 `db`、`static_files`、`rocksdb`。这不是 Besu data 探测器。[只读 builder](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/provider/src/providers/database/builder.rs#L101-L123)、[目录约定](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/provider/src/providers/database/builder.rs#L145-L166)

Storage V2 文档说明历史索引和交易查找进入 RocksDB、changesets 进入 static files；固定源码中的 latest state 根据设置读取 HashedAccounts 或 PlainAccountState，storage 与 trie root 也走对应 Reth 表。不能因为 Besu 与 Reth 都有 hashed account 概念就假设字节编码一致。[Storage V2 文档](https://reth.rs/run/faq/storage-v2)、[固定 latest state](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/provider/src/providers/state/latest.rs#L49-L110)

## 4. 路径 A：REVM + 原生 Besu storage adapter

建议把直接读旧 data 的首个交付做在这一层，先不依赖完整 Reth 节点启动。它把问题限制在 Besu schema 解码、状态视图与 EVM 执行之间，能先证明最关键的物理兼容。

概念模块（尚未实现）：

- `BesuDataMetadata`：核对已确定的 BONSAI v3 与文件集合；首版对其他格式/版本明确拒绝，不做自动升级。
- `BesuSnapshotReader`：只读打开一致的副本，锚定 head hash、高度及状态根。
- `BesuChainReader`：直接读取 canonical 映射、区块、交易和收据。
- `BesuStateView`：按 BONSAI v3 的实际 flat/trie 策略读取指定可用状态的账户、代码、storage 和 trie；partial flat 必须回退到正确根的 MPT，不存在、数据缺失、格式错误和历史已裁剪必须区分。
- `RevmDatabaseAdapter`：把上述视图接到 REVM 的窄读取接口。
- `ExecutionOverlay`：执行时先写隔离的变化集；只有另行实现并验证持久化模块后才更新磁盘。

REVM Database / DatabaseRef 的核心读取接口为账户、按 code hash 的代码、账户 storage 和历史 block hash；DatabaseRef 使用不可变引用，可通过已有 wrapper 转成 Database。它不要求 Reth 的区块表和 static files。[固定 REVM 接口](https://github.com/bluealloy/revm/blob/6b2e655b91f21c3a21770bed78def5b379ed1d17/crates/database/interface/src/lib.rs#L65-L95)、[DatabaseRef](https://github.com/bluealloy/revm/blob/6b2e655b91f21c3a21770bed78def5b379ed1d17/crates/database/interface/src/lib.rs#L148-L177)

代码键是必须单独处理的接缝：BONSAI v3 元数据本身不代表代码键一定是哪一种策略，reader 仍须识别实际 code-by-account-hash / code-by-hash 策略。按账户标识存代码时，不能把 `code_by_hash` 翻译成对 code CF 的同名哈希 get。REVM 的 AccountInfo 可携带 `Some(Bytecode)`；仅当该字段为 None 时才按 code_hash 补加载。因此可在 basic(address) 读取账户时同时按已识别的 Besu 策略加载代码、校验其 code hash 并填入，或另外构建明确标识为派生数据的 codeHash 索引。具体接线仍需数据副本验证。[固定 AccountInfo](https://github.com/bluealloy/revm/blob/6b2e655b91f21c3a21770bed78def5b379ed1d17/crates/state/src/account_info.rs#L34-L61)

REVM DatabaseCommit 接收执行产生的账户变化，其接口本身不是 Besu 的区块级持久化、MPT 更新、trie log、收据和崩溃恢复规范。不能把实现该方法等同于完成 D2；建议把可失败的磁盘提交放在显式、可测试的区块存储事务中。[固定 DatabaseCommit](https://github.com/bluealloy/revm/blob/6b2e655b91f21c3a21770bed78def5b379ed1d17/crates/database/interface/src/lib.rs#L98-L145)

路径 A 的首版优势是读取接缝较窄。它仍需要另外完成区块执行外围规则、状态根构建、QBFT、P2P、交易池、RPC 与节点运维，不能把 reader 的完成当成完整节点完成。

## 5. 路径 B：Reth 组件 + Besu Provider / 存储适配

先复用路径 A 的 reader，再按实际消费接口实现 Reth provider，避免直接把整个 Besu 映射到全部 Reth typed tables。

高层接口确实存在，但范围较宽：StateProvider 除基础账户与 storage，还组合 state root、storage root、proof 和 hashed post-state 能力；StateProviderFactory 区分 latest、historical、pending，并明确状态是执行完目标块之后的状态。FullRpcProvider 还要求区块读取、链配置和阶段 checkpoint 等能力。只接四个 EVM getter 不足以让所有默认 Reth RPC/同步/生产模块工作。[固定 StateProvider](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/storage-api/src/state.rs#L31-L45)、[Factory 状态语义](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/storage-api/src/state.rs#L127-L166)、[FullRpcProvider](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/storage/storage-api/src/full.rs#L1-L28)

可以分三种整合方式：

1. **自定义 reader/provider，独立组装需要的 Reth 组件。** 旧数据仍由 Besu adapter 在运行时读取；先接区块查询和有限 RPC，逐项扩展证明与历史状态，具备直接读旧库的真实含义。标准节点 builder/launcher 的固定 provider 创建过程可能需要绕开或修改，须通过编译 spike 确认。
2. **旧 Besu 基础层 + Reth 新数据层。** 新块写入 Reth 格式，查询与执行正确合并旧基础和新覆盖层；要为删除账户/清空 storage 的 tombstone、状态根、历史边界和重组定义一致规则。这是 D1，原版 Besu 不能自动理解新增 Reth 层。
3. **从 Besu reader 导入 Reth schema。** 可以避免从创世执行全部交易，也可以用于诊断和索引，但转换完成后默认运行时读取的是 Reth 新库。若要求运行时直接用原 data 而不做全量转换，这条路径不满足该要求，不能作为主方案替代。

若坚持使用默认 DatabaseProvider 并给它做 Besu-backed Database，必须实现 typed tables、游标、历史索引、proof/trie、stage checkpoints、写事务和 static file 交互的全部实际调用语义；这已经是深度适配，不能估计成“把 MDBX 改为 RocksDB”。

Reth 的网络 wire types、发现/连接、下载器、交易池、RPC 服务与工具模块可以逐项评估复用；是否能直接使用取决于 provider、primitives、执行与链规则的 trait bounds。本轮没有编译验证任何定制 provider，因此不承诺所有默认组件可无修改重用。固定 NodeBuilder 源码仍明确提到其默认启动对 Beacon/Engine API 的假设；QBFT 需要自己的驱动与网络消息实现。[固定启动边界](https://github.com/paradigmxyz/reth/blob/b9abbcc1b982755baa9021e6874e2e58936ca65f/crates/node/builder/src/builder/mod.rs#L133-L151)

## 6. 两条路径的相对投入与风险

| 维度 | A：REVM + Besu adapter | B：Reth + Besu provider / 混合存储 |
|---|---|---|
| 首个直接读旧 data 的证明 | 接口窄，适合作为起点 | 应先复用 A 的 reader，否则同一 schema 难题仍存在 |
| 区块、账户、storage 只读 | 自建格式层与查询 | 自建格式层，再适配对应 Reth traits |
| 最新状态执行 | REVM 窄接口较明确 | 最新 Reth 使用 evm2，额外考虑执行类型和接口选择 |
| 交易池/RPC/P2P | 外围需要自建或选择组件 | 可复用面较多，但有 provider 和链规则适配成本 |
| 历史状态/proof | 取决于原 data 实际保留信息，需 trie/log 视图 | 不会因接入 StateProviderFactory 自动获得缺失历史 |
| 新块写到独立新库 | 需自行定义 overlay 和持久化 | 可使用 Reth 布局，但必须解决跨库一致性；属于 D1 |
| 继续写回 Besu 原格式 | 要实现并验证完整 D2 写路径 | 同样要做 Besu 写路径，还需避免默认 Reth writer 绕过它 |
| 原版 Besu 接回读取 | D2 验收后才可承诺 | Reth 新层或转换库不能自动满足 |
| 升级耦合 | 主要受 REVM 接口和 Besu schema 影响 | 同时受 Reth provider/storage/engine 演化和 Besu schema 影响 |

没有真实数据规模、格式样本和编译 spike，当前不能给出可信的固定工期，也不能断言完整节点路线 A 一定比 B 更省投入。可确定的是两条路径都需要相同的 Besu 原生 reader；应把它做成共享模块和第一项可独立验收的开源交付。

## 7. 建议的第一轮验收

1. 从用户提供的一致副本只读核对 BONSAI v3，列出原生列族、flat/code 策略和关键元数据，读取 genesis/head 的 hash 与状态根；全过程无自动建表、迁移或修复。收据 reader 必须兼容 v3 的 receipt compaction，不能把旧 receipts 的布局假设直接套用。
2. 直接读取样本区块、交易、收据、EOA、合约代码和 storage；与原版 Besu 的同一高度结果比较。RPC 是对照证据，不能成为 reader 的数据来源。
3. REVM 在已核对状态视图上执行只读调用与选择区块的隔离验证；区分“已保存原始数据能读取”和“历史状态仍可恢复”。Bonsai partial flat 的缺失不能直接解释为链上账户不存在。
4. 若选择 Reth 路线，做独立编译 spike：只接一个有限 reader/RPC 能力，列出尚未实现的 trait 方法，禁止用伪默认数据让调用通过。
5. D1、D2 分别验收：D1 测覆盖层和读边界；D2 必须在副本上由 Rust 写入并经原版 Besu 重新打开、继续校验/执行，另测中断写入恢复。通过之前不对原库开启写模式。

本轮已确认目标元数据为 BONSAI v3，但尚未验证真实 data 的可打开性、RocksDB 版本/压缩/比较器兼容、原库完整性与保留范围、所有 Reth trait 的外部实现可编译性、两种执行引擎与目标链规则的一致性、任何性能或故障恢复结果。
