# QTSOS 数据库与完整区块执行

日期：2026-11-27，版本0.4.0。实现入口为 `crates/chain`，对外核心接口为 `Chain::open` 与 `Chain::import`。该模块不依赖Besu数据库；可选旧库适配位于 `qtsos-storage-import`。

## 数据归属与格式

正常节点数据位于指定 `--chain-dir` 的 `chain.db/`，底层为RocksDB，schema由QTSOS定义，名称 `QTSOS_CHAIN`，版本2。未知版本、链ID/创世块或规则指纹不一致时拒绝打开，不自动迁移或重置。

当前使用default column family，键格式如下：

| 键 | 值 |
|---|---|
| `qtsos:metadata` | JSON：格式/版本、链ID、创世哈希、规则指纹、链头高度/哈希、状态根、账户数量、验证者及未决投票快照 |
| `n` + 32字节节点哈希 | 账户/存储MPT的规范RLP节点；每次读取复核内容哈希，短节点按Ethereum规则内联 |
| `c` + 32字节代码哈希 | 合约字节码；每次读取复核代码哈希 |
| `p` + 地址哈希 | 20字节地址preimage，供显式导出/完整状态审计 |
| `s` + slot哈希 | 32字节slot preimage，供显式账户导出；slot值存于storage trie叶子 |
| `b` + 8字节大端高度 | 原始区块RLP，当前为16字段London头及交易/空ommers |
| `h` + 32字节块哈希 | 高度索引；使用QBFT规范块哈希 |
| `t` + 32字节交易哈希 | `[height, index]`查找索引；查询时复核原始交易哈希 |
| `qtsos:index-version` | 派生查找索引完成标记；旧0.2数据库自动重建，不重置链或状态 |
| `r` + 8字节大端高度 | 规范共识收据的RLP列表；legacy为list，type-1/type-2以字节串保存带类型前缀的封装 |

账户Trie叶子为Ethereum标准 `[nonce, balance, storageRoot, codeHash]`，storage Trie按slot加载和修改，字节码按hash单独保存。正常执行不枚举全部账户/slots或复制整个世界状态。metadata规则指纹绑定链ID、创世哈希、执行profile、epoch、出块间隔、合约大小上限及mining beneficiary。

初始化从原始genesis的alloc建立状态并复算创世状态根。目标目录为空或已属QTSOS；检测到Besu元数据或源RocksDB目录时拒绝在其内部创建。当前schema不进行Besu原格式写回或目录互换。

## 执行与提交

每块创建只保存本块变更的状态overlay并克隆小型验证者快照，按需读取数据库，完成以下流程：

1. 校验高度/父块、QBFT头与提交证书、验证者成员和法定票数，验证交易根。
2. 解码legacy、EIP-2930、EIP-1559交易；验证规范编码、签名标量、low-S、恢复身份和链ID。兼容历史未受EIP-155保护的legacy交易。
3. REVM London执行每笔交易；开启nonce、余额、费用、EIP-3607、内在gas及交易有效性校验，并检查声明gas不超过区块剩余额度。
4. 将有效交易的结果依序应用到本块overlay。REVERT/异常终止可以形成有效失败收据，保留nonce及费用变化；其调用局部状态和日志按EVM语义回滚。
5. 处理账户触碰、空账户清理、创建、自毁、代码及非零storage。BLOCKHASH使用本地规范链的256块窗口。
6. 生成带正确交易类型前缀的共识收据，计算累积gas、日志bloom及收据Trie；仅更新变更slot、账户及其祖先路径，计算世界状态根；空块直接沿用已验证父状态根且不生成新Trie节点。
7. 核对header的gasUsed、logsBloom、receiptsRoot、stateRoot；任一失败即丢弃整个内存候选状态与投票变化。
8. 单个WriteBatch同时写新增Trie节点、代码/preimage、区块、收据、链头与验证者快照，启用WAL及sync写入；成功返回后才切换进程内链头。

当前profile零区块奖励。London交易基础费不计入受益人，优先费记入配置的mining beneficiary；EVM COINBASE使用该地址，header coinbase仍为提案者。未启用未知奖励、插件、分叉或自定义执行规则。

写入I/O错误可能使调用者无法立即判定批次是否已持久提交；此时实例禁止继续导入，要求重启读取数据库确认结果。不能把普通验证失败与不确定I/O结果混为一谈。

## 恢复与验证

打开已有库前先只读检查格式与链身份，日志写临时目录；确认归属后取得RocksDB独占写锁。普通重启校验创世块、当前链头/收据、metadata和状态Trie根节点，复用本地原子提交的验证者快照。后续读取每个Trie节点/代码时核对hash，缺失或损坏明确报错，不能按空账户或零slot处理。这是一种本地检查点信任模型：不再每次启动都从创世重验全部历史，也不代表验证过整块磁盘上的每个未访问对象。

当前只接收已确认链的直接后继，不自动重组/回滚。RPC若落后或在本地已确认高度给出冲突哈希，停止同步。网络区块和离线 `import-block` 共用同一导入入口。

数据库测试覆盖三种交易连续导入、执行结果篡改、无效交易导致整块回滚、nonce/余额/费用/gas、重启后的BLOCKHASH、状态损坏、路径保护和链身份。子进程在已提交块后直接exit跳过析构，父进程重开恢复；该测试验证进程退出/WAL路径，不等同于硬件掉电试验。

Ethereum/tests固定提交 `faf33b471465d3c6cdc3d04fbd690895f78d33f2` 的13例London参考向量提供独立gas、bloom、收据根和完整post state预期。测试对照PoW向量时在测试内单独处理其2 ETH区块奖励；适配QBFT证书并减去该奖励后，还验证真实数据库提交及重启恢复。原始来源、SHA-256和许可与向量一起保留。

## 升级与离线审计

v1旧库不会静默升级，使用 `qtsos migrate --genesis ... --chain-dir ... --backup-dir NEW_DIRECTORY`。升级先复核v1历史证书/收据和当前完整状态根，再通过RocksDB checkpoint保留原库，然后在单个同步WriteBatch中发布v2 Trie与metadata。备份必须在源chain目录外；目录必须新建。原始块、哈希、资产、收据及验证者状态不变，v1的旧`a`记录暂时保留，v2不读取它们。

`qtsos audit --genesis ... --chain-dir ...` 显式重验全部历史证书/收据、重建验证者集合，并通过与增量库不同的triehash实现重算当前完整状态根。它不重新执行全部历史交易；新同步区块已在导入时逐笔执行。审计/CLI须在节点退出、释放写锁后执行。v1备份用于恢复原数据和旧二进制；不能将v0.3指向已升级v2库。

需要从创世再次独立重算历史时，使用 [`qtsos replay`](offline-history-replay.zh-CN.md)：输入不可变的连续RLP区块文件与原始genesis，输出新数据库，明确指定目标高度/哈希；不会从现有数据库或快照信任执行状态。

RocksDB配置64 MiB block cache、两个32 MiB write buffer、Bloom filter及256个打开文件预算。预算针对存储层，不构成整个进程RSS硬上限；EVM、本块overlay和网络包仍会消耗内存。

## 当前验证与限制

- 512账户下80次增量修改与独立全量root一致，包含清零、重复修改和共享storage子树；未修剪时旧root仍可读；启用修剪后不保证旧状态Trie仍存在。空overlay不写Trie节点。
- 既有独立London向量、整块回滚、崩溃恢复、代码/状态篡改与跨重启BLOCKHASH回归通过；新旧库迁移和备份恢复路径单独验证。
- 新库经真实Besu重放测试链0–1109，逐块字段、四笔收据和合约账户状态差分通过，见 [报告](test-results/storage-v04.json)。修剪/重启后的测试链0–3490差分见 [报告](test-results/storage-pruned-v04.json)。现网全历史同步状态以运行报告为准，不能将测试链差分视为现网验收。
- 可选 `run --prune-state` 首次启动及每10万块标记当前账户/所有storage Trie，独立重算root后清理不可达的`n`节点并压缩。离线也可用 `qtsos prune-state`。保留全部历史区块/收据，以及配置窗口内的历史状态Trie；窗口默认1且包含当前链头，配置持久化，窗口外不保证可读。默认不自动修剪。不能直接应用单棵Trie库的局部删除列表，因为节点可能被多个账户共享。
- 修剪临时持有当前可达节点集合，上限200万hash，超过预算停止；运行期间持有状态锁，会暂缓导入/查询。当前实现未修剪代码或preimage。
- 全状态导出和显式全状态审计仍会临时物化全部状态，只应作为离线诊断；普通同步/查询不走此路径。RPC支持窗口内的历史账户查询与call/estimateGas，详见[历史状态窗口](state-history.md)和[RPC矩阵](rpc-compatibility.md)。
- 原生P2P可重建由空交易根和空ommers根唯一确定的空body，仍走相同QBFT与执行校验。最多请求512个头、128个body，接受peer的合法前缀响应。
- 已有HTTP RPC、持久化交易池及原生P2P；主动QBFT和持久化本地签名日志见[钱包与主动QBFT](shieldbft-wallet.zh-CN.md)，本地逐台接管见[接管验收](local-takeover.zh-CN.md)。真实历史、公开负载、磁盘容量及服务器接管仍是后续发布门槛，当前测试限定本地。
