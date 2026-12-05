# QTSOS 开发状态

2026-12-06 抗量子第三阶段：独立本地混合共识配置已接入 Proposal、Prepare、Commit、RoundChange、嵌套证明和最终区块提交证书的双重认证。传统与 PQ 私钥均保留在独立签名器内，完整签名消息先写入主库和独立锚点再返回，继续保留防双签、fencing、prepared 锁、备份恢复和回退保护。见[混合共识与恢复说明](hybrid-consensus.md)。现有链规则不变；合约授权迁移、待处理见证广播及现有链启用仍未完成，不能据此宣称全系统或现网已获得抗量子保护。

2026-12-03 当前功能与缺口以[开发清单](development-status.md)及其[机器可读源](development-status.json)、[RPC 矩阵](rpc-compatibility.md)为准。下文保留历次构建与验收记录，旧测试数量、哈希及“当时尚未实现”的描述属于历史证据。现已支持可配置历史状态窗口、状态证明、区块收据、索引交易查询、轮询过滤器及有界访问列表生成；本轮仍仅本地验证，未重跑真实服务器接管或新的完整混合五节点接管。

2026-12-02 文件与模块命名整理：21 个已跟踪路径统一为 ShieldBFT / storage-import；当前主分支文件及目录名不含旧客户端或旧共识名称。可选导入包为 `qtsos-storage-import`，保留原构建参数与 Rust 模块的兼容入口。108 项完整本地回归、严格 Clippy、新旧 feature 检查、默认构建及示例生成通过；旧版→新版→旧版同库/签名日志接续与双向 P2P 验收通过，5 个测试进程和 6 个端口已关闭。共识实现、数据库指纹和 wire 编码字节未改，历史记录与来源归属保留。默认 release 与 debug 兼容路径 SHA256 `15009b18a57231e3fdb4b0140b1d90b72604977bd592ce4048dfadb09a716603`；详见[路径整理验收](test-results/path-renaming-validation.json)。

2026-11-29 大消息传输增量：已实现大交易入池/持久化/公告分批取回、QBFT大提案、完整大body同步、有界广播缓存与全节点收发处理名额、独立帧期限及慢读写清退。固定默认构建通过两组2个QTSOS+3个Besu验证者及两个交叉读节点的验收：默认9/10 MiB预算下双方各自产生约8 MiB区块；显式扩大预算后双方各自产生约12 MiB区块。两组七节点0–14字段及各4笔收据一致，停机无peer复查分别在38/53高度核对资产。最新完整工作区103项、RLPx 6项及严格Clippy通过。证据和Besu资源参数要求见[大块传输说明](large-transport.zh-CN.md)与[汇总](test-results/large-transport-validation.json)。

离线历史增量：已实现从创世allocation到固定目标的流式全历史重执行与Besu本地差分。原规则测试链0–30009、真实30000 epoch边界、24 MiB交易、7亿Gas、3 MiB合约及65536精确边界通过；共21笔收据和12组非法历史核对通过。发现并修复失败CREATE收据的`contractAddress`语义；三种交易类型RPC回归已加入。最新全工作区98项及严格Clippy通过。固定默认构建、参考复用方式、源文件哈希与清理证据见[离线验收汇总](test-results/offline-history-validation.json)及[复现说明](offline-history-replay.zh-CN.md)。这仍是本地188868验收，原链真实全历史与服务器接管未在本轮验证。

日期：2026-11-29，版本0.5.0。当前为隔离验证者开发版，默认run仍为普通节点。已有本地钱包/签名命令、主动QBFT、持久化交易池、本地投票管理，以及统一接管预检、健康检查和Prometheus运行指标；新增独立进程签名器、共享权威的跨实例fencing、独立锚点与保护状态备份恢复。独立签名模式已完成5个Besu26.2.0逐步替换为5个QTSOS。现网同步保持停止，本机现网数据库已按授权删除；现网五个验证节点未改动。

## 本阶段已有实现

- `qtsos-protocol`：链编码、签名交易、QBFT证书/成员/法定票数、投票和epoch。
- `qtsos-chain`：QTSOS_CHAIN v2自有schema，账户/代码/storage、区块、共识收据、链头、配置指纹及验证者快照。
- 完整London执行路径：legacy/type-1/type-2授权与交易有效性，REVM逐笔执行，处理创建/回滚/日志/storage/自毁；核对gasUsed、bloom、receiptsRoot和stateRoot。
- 单批原子提交与同步WAL，验证失败不推进状态；I/O结果不确定时禁止继续导入并要求重开确认。
- `qtsos-node`：原生RLPx/eth-68，静态enode入站/出站连接、重连、批量区块下载、独立执行和区块/交易传播；能够向其他节点提供区块头、区块体、收据和池交易。
- 有界交易池：签名/链ID/nonce/余额/费用检查、pending/queued、同nonce提价替换、过期及已确认交易清理。
- 正常节点的交易池使用独立同步WAL日志；原始交易与最初入池时间持久保存，替换原子提交，重启依据当前链状态重验并恢复，TTL不重置。
- 统一接管预检：`qtsos doctor`和`qtsos_preflight`共用规则，核对链身份、运行参数、参考高度的hash/stateRoot、目标成员和warmup/validator阶段；验证者预检实际查询当前独立签名授权，旧进程退出由外部控制器核对。
- 健康与指标：独立的存活/诊断工作入口，区分RPC、同步和验证者就绪；记录真实导入、入池、失败、延迟、连接/订阅、轮次和epoch，慢RPC配额耗尽时诊断仍可访问。
- WebSocket JSON-RPC：共用 HTTP 监听端口；`newHeads`、`logs`、`newPendingTransactions`、取消、连接级生命周期、显式 Origin 与慢连接/队列/订阅配额限制。见 [订阅说明](websocket-subscriptions.zh-CN.md)。
- HTTP JSON-RPC：账户/区块/交易/收据/日志查询、只读call与gas估算、发送原始交易、费用及池状态；请求大小/并发/时间限制、显式CORS、JSON-RPC批量和notification。
- v2状态库按内容hash保存MPT节点和代码，以本块变更增量计算root；v1显式迁移先验证旧root并保存checkpoint备份。
- `run`同时运行同步、交易池与RPC，持久保存独立P2P身份；停机等待在途工作，支持数据库重开接续。派生哈希/交易位置索引兼容回填旧库。
- `init`、`status`、账户/storage/区块/收据查询、`import-block`，以及从RPC下载后执行再提交的 `sync`，支持有界follow和重启接续。
- 默认节点独立运行；BONSAI 导入工具须显式启用 `storage-import`，入口为 `storage-*`；旧 feature/命令别名仅为兼容保留。
- 多共识仍仅预留接口；PQ 已有具体离线算法与协议实现，链上强制策略尚未接入且在旧链验证器中明确拒绝。

详细流程、schema和限制见 [数据库与执行](qtsos-database-execution.zh-CN.md) 和 [网络/交易池/RPC](qtsos-network-rpc.zh-CN.md)，运行命令见 [README](../README.md)。

## 验证证据

- Ethereum官方London参考向量13例，独立预期覆盖gas、bloom、收据根、完整post state、创建、回滚、日志、存储清零与自毁；测试中单独处理参考PoW奖励，QTSOS QBFT不发行它。
- 同一批状态转换适配QBFT证书后，经原生QTSOS数据库导入/提交和重开恢复验证。
- 三类交易序列，签名/chainId/nonce/余额/费用/gas异常、错误执行输出、整块失败、BLOCKHASH、库内状态篡改、路径及配置身份保护。
- 跳过析构的子进程退出与WAL恢复；本机HTTP同步执行/重启接续/无效状态及已确认链冲突停止。
- 本机QTSOS双节点通过真实RLPx同步、执行、入池及交易传播；错误网络/请求ID、压缩长度炸弹、RPC慢请求/并发配额和断开恢复回归。
- 官方Besu26.2.0 → QTSOS → 第二个Besu隔离网络，第二个Besu只配置QTSOS静态peer。三方共同高度1109的区块哈希和状态根一致，四笔legacy/type-1/type-2交易的收据及两条合约日志逐字段一致。见 [隔离联调报告](test-results/local-interoperability-v03.json) 和 [复现步骤](../tools/interop/README.md)。
- 用户提供的现网静态peer经原生eth/68握手核对创世哈希，并验证第1–3块的QBFT证书及完整执行结果。三块均为空块；未追赶当前链头，未发送现网交易或验证者签名。见 [现网限量报告](test-results/chain-88868-native-v03.json)。
- 保留前阶段QBFT官方codec、投票/epoch、BONSAI原生样本及Java JNI9.7.3参考数据测试。旧阶段14个参考源文件读取前后SHA-256一致属于合成数据证据。

前一轮完整工作区60项自动化测试已通过，随后新增的旧链头回复竞态回归单独通过（当时共61项），其中两个参考执行测试各遍历13例独立London向量；单独运行的上游RLPx库6项测试也通过，包含EIP-8向量。0.4接口阶段新增两项RPC回归，并运行runtime全部8项通过；该阶段没有重复全工作区测试。构建、测试、格式及Clippy命令见README；本机为Rust1.91.1/macOS arm64。GitHub CI包含默认独立构建、全feature检查及上游测试，尚未在远端执行。

新增证据：512账户下80次增量更新与独立全量root一致；新旧库迁移/备份和损坏拒绝、空body推导仍强制执行/块数上限、256组签名的独立k256交叉校验。新库与官方Besu的测试链0–1109逐块/全部收据差分已通过，见 [报告](test-results/storage-v04.json)。现网RPC地址尚未提供；现网报告不能用隔离链证据替代。

实际修剪与重启后的Besu差分见 [0–3490报告](test-results/storage-pruned-v04.json)，包含四笔交易全部收据与同高度合约账户状态。现网829,410块的修剪/全证书及当前完整状态审计见 [报告](test-results/chain-88868-state-pruning-v04.json)：源库文件占用3,833,937,920降至650,366,976字节，root和全部区块/收据核对通过。该报告是前缀审计，不是固定目标6,601,296已完成的证明。

本轮 WebSocket 完整工作区回归90项通过，新增8项订阅测试最终复验通过，实际二进制的 Node.js 原生 WebSocket CLI 冒烟7项检查通过；严格Clippy与格式检查通过。全部测试在本地完成并关闭测试服务，见 [WebSocket验收报告](test-results/websocket-validation.json)。


统一预检与观测增量验收：完整工作区all-features/release **95项通过**，最终默认构建的诊断集成5项、原生Node.js WebSocket冒烟7项通过；严格Clippy、格式及Python语法检查通过。固定默认构建完成独立签名模式14阶段、7次客户端切换、22次epoch变更，包含12次doctor预检与6次错误检查点拒绝、41份健康/指标快照；其中8份在缺少quorum的受控故障中正确报告验证者未就绪。独立Besu从五个QTSOS重放本地0–132块，逐笔核对101笔交易收据和日志，持续负载91笔。五份QTSOS数据库离线审计通过。全部41个已记录测试进程退出、30个TCP端口和Unix控制socket关闭。汇总见[统一预检与观测验收](test-results/health-validation.json)，逐阶段证据见[完整接管报告](test-results/health-takeover-local.json)。

当前交付的默认release/debug兼容路径均为SHA256 `fe05402b4ae222f3b6c7edc94cb9fbf56f8da9967b785bb3e18c12fb17b86d67`，不启用可选Besu存储工具；上方旧报告哈希保留为历史证据。全部验证仅使用本地隔离链188868，未连接现网或操作真实服务器。健康检查是运行状态评估，预检是只读的局部资格检查；旧实例排他与原始密钥副本仍属于外部交接边界。

## 后续发布门槛

| 门槛 | 状态 |
|---|---|
| 用户现网接入、全历史及同高度差分 | 已在现网同步并执行验证到2,963,812，固定目标6,601,296尚未完成；按用户要求停止同步并删除本机现网数据库，全历史与现网RPC差分待完成 |
| 离线从创世重执行与原规则本地差分 | `qtsos replay` 已实现；本地188868原规则历史0–30009、合约65536精确边界、21笔收据及12组非法历史通过Besu26.2.0差分；不代表原链真实历史已验收 |
| 自有状态库与完整执行 | 已有支持profile内的实现和本地验证；真实历史、压力及容量验收待完成 |
| 增量Trie/按slot存储、状态缓存预算、历史状态和恢复优化 | 增量磁盘MPT、slot按需读取、缓存预算、本块overlay、检查点及audit已实现；状态修剪和持久历史窗口及查询已实现；完整归档、块体/收据保留策略和长期容量验收待完成 |
| 原生devp2p/eth下载、交易广播 | 静态peer和eth/68已实现并通过Besu互操作；UDP发现、snap、NAT未实现 |
| 对外JSON-RPC、交易池与节点生命周期 | HTTP/WebSocket、三类订阅、轮询过滤器、历史状态查询与证明、区块收据与索引交易、访问列表生成均已实现；保留有界资源、持久化交易池、预检/健康/指标；完整参数范围和限制以当前RPC矩阵为准 |
| 主动QBFT提案、Prepare/Commit、换轮、签名器及防双签 | 已通过隔离混合网络；新增独立签名器、同一权威的排他进程会话和持久epoch接管、prepared/签名继承、旧日志/备份/链状态回退保护；完整私钥及锚点复制、硬件防回滚和独立审查仍未覆盖 |
| 独立签名器生命周期与恢复 | init/serve/status/handover/backup/restore、RLPx静态ECDH委托已实现；本地5项集成及独立签名模式14阶段通过，跨服务器认证通道和分布式HA未实现 |
| ML-DSA具体算法、绑定/密钥注册/混合证明/资产授权迁移 | 未实现 |
| 五节点混合运行、故障、逐台接管及回退演练 | 已验证本地5个Besu逐台替换为5个QTSOS、回退后再次接管、持续交易差分、SIGKILL池恢复和3+2静态分区恢复；真实服务器接管和回退按当前范围暂不运行 |
| 密码协议审查与生产安全评估 | 未完成 |

当前profile限定London、区块头验证者、零区块奖励和空ommers；未知插件、合约验证者或之后分叉不作兼容承诺。0.5具备隔离验证者能力，真实服务器接管和回退仍未验收。

存储约束更新：用户提出本机空间不足后，现网同步安全停止在2,963,812块，固定目标仍为6,601,296，尚未完成全历史验收。先清理可再生成的debug编译缓存，随后按用户明确授权删除本机现网数据库及v1备份，共释放2,911,856 KiB（约2.78 GiB）；未操作服务器Besu。源码、配置、网络身份、隔离测试数据和历史证据保留。当前没有区块体/收据历史裁剪功能；本轮不再继续现网同步。

0.4功能验收更新：独立链188868与官方Besu26.2.0实测完成32项RPC/EVM、14项交易池、2项真实验证者变更、10项CLI及8项无peer重启检查，共66项通过。修复已确认交易缺少blockTimestamp的问题，补充QBFT验证者只读RPC；投票写接口明确拒绝。新增时间戳和验证者切换回归后，runtime全部8项通过，Clippy全workspace/all-targets/all-features及格式检查通过。该阶段没有重新宣称全工作区或现网全历史验收完成。详情见 [功能验收](rpc-cli-acceptance.zh-CN.md)。

0.5新增能力、隔离验收和复现步骤见 [钱包与主动QBFT](shieldbft-wallet.zh-CN.md)。0.4的66项验收和历史同步记录保留为当时证据，不代表现网全历史或本轮生产接管已经完成。

0.5最终验证：完整工作区all-features/release共74项自动化测试全部通过；Clippy全workspace/all-targets/all-features、格式与Python语法检查通过。固定SHA256的默认0.5构建通过真实2个QTSOS+3个Besu混合网络五阶段验收，包含6笔CLI交易、候选加入后实际签名再退出、重启和quorum故障恢复。0.4旧库的10项离线CLI检查也通过。见 [0.5报告](test-results/active-shieldbft-v05.json)。全部测试进程已退出，现网同步未恢复。

交易池与逐台接管增量验证：完整工作区all-features/release共77项通过，上游RLPx另6项通过；Clippy全workspace/all-targets/all-features、格式、Python语法及默认独立构建通过。固定二进制和脚本SHA256的最终隔离验收13阶段全部通过，包含五个验证者逐台接管、一次回退后重接管、95笔持续负载、SIGKILL池恢复、3+2静态分区及恢复。独立Besu非验证节点从全QTSOS网络重放本地0–131块，比较105笔交易全部收据及日志；五个QTSOS库停机后各自通过全部证书与当前状态根审计。测试进程和30个测试端口已清理。见[汇总报告](test-results/takeover-validation.json)、[完整阶段报告](test-results/takeover-local.json)和[复现说明](local-takeover.zh-CN.md)。一次中间复验因并行编译时Besu启动RPC查询超时失败，清理后加入有界启动重试并关闭NAT，最终独立复验通过；失败报告路径保留在汇总中。此结果只覆盖本地测试历史，不代表现网历史或生产接管已验收。

独立签名器增量验证：最终完整工作区82项通过（含5项签名器集成），上游RLPx6项通过；Clippy、主工程/传输库格式及Python语法通过。独立签名模式14阶段通过，包含22次epoch授权、五台逐台接管/回退、当前备份离线恢复和恢复后出块。独立Besu从五个QTSOS重放本地0–131块、比较97笔交易收据和日志，其中87笔为持续负载。五份QTSOS库通过停机审计；53个受控子进程PID核对均已退出，30个TCP端口及Unix控制socket关闭。首轮发现macOS接受的Unix连接继承非阻塞模式导致大同步帧Broken pipe，新增20块历史批量接入回归并显式切换为带超时的阻塞连接后复验通过。见[签名器说明](independent-signer.zh-CN.md)、[签名器汇总](test-results/signer-validation.json)及[完整阶段报告](test-results/signer-takeover-local.json)。交付的release和debug兼容路径均为SHA256 `f832f2d06069fc04c6c1eadc31d764f00f037b67be7c69c304e5004d5d263483`的已验收独立构建。保护范围仅为共享权威和保留锚点的受控实例；本轮没有现网或生产服务器操作。
