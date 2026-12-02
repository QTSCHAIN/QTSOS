# 本地逐台接管与交易池持久化验收

日期：2026-11-28。所有流程仅使用链188868、固定公开测试密钥、回环RPC/P2P和独立测试目录。现网88868及其配置、数据和密钥不参与本流程。

新增独立签名模式可使用`--independent-signers`，为五个验证者分别运行签名进程和独立锚点，并增加fencing、备份及离线恢复验收。运行方式与保护范围见[独立签名器](independent-signer.zh-CN.md)。下方原13阶段报告保留为内嵌密钥模式的历史证据。

## 验收边界

本阶段沿用已经授权的公开接口：通过HTTP JSON-RPC提交及查询交易，通过现有CLI签名、启动与离线审计，通过`TransactionPool`公开接口验证恢复语义。不会通过直接修改数据库记录制造成功结果。

- 初始五个官方Besu26.2.0验证者，验证者集合和创世身份在整个接管过程中保持不变。
- 连续向网络提交legacy/type-1/type-2转账、合约存储/日志及失败调用；初始阶段通过CLI部署合约。
- 每次替换先启动不签名的QTSOS并同步；旧Besu进程退出后，其余四个验证者再确认两个新区块，追赶节点核对同一高度后才启用原验证者身份。
- 依次形成1/4、2/3、3/2、4/1和5/0的QTSOS/Besu组合；2/3阶段额外回退一个验证者至Besu，再由QTSOS重新接管。
- 每个阶段核对新增全部区块的hash、stateRoot、transactionsRoot、receiptsRoot、gasUsed及logsBloom，逐字段比较其中全部交易的收据和日志。
- 暂停交易生成并等待在途交易确认后，比较所有测试账户的余额、nonce、合约代码和storage，避免把不同高度的最新账户值误判为不一致。
- 检查新接管QTSOS确实提出已确认区块并贡献commit签名，不能仅以其能同步区块作为接管成功条件。
- 全QTSOS阶段验证4/5继续、3/5停止、SIGKILL恢复pending/queued和替换交易、填补nonce缺口后入块及已确认交易清理。
- 重启成3+2静态节点分组，检查实际peer身份、两组都不能最终确认，并在恢复全连接后验证待处理交易传播和确认。此项是受控重启形成的分区，不是任意消息时刻的网络故障注入。
- 最后启动一个不在验证者集合中的Besu，只连接五个QTSOS，从创世同步到共同目标高度并逐块/逐收据比较；停机后对五份QTSOS数据库分别执行离线audit。

这是诚实验证者条件下的本地交接演练。等待确认高度前进的步骤不提供跨机器复制私钥、任意回滚签名日志或恶意旧实例仍在运行时的防双签保证；后续仍需独立签名器与更完整故障模型。

## 统一预检与运行观测

最新脚本在每次QTSOS接管中调用实际二进制的 `doctor`：普通预同步节点通过 `warmup` 检查后才停止并切换到验证者；验证者启动后再通过 `validator` 检查，独立签名模式要求当前有效会话。参考节点与固定交接高度由本地脚本指定，并验证错误检查点被拒绝。预检规则、健康与运行指标的接口见[网络/RPC说明](qtsos-network-rpc.zh-CN.md)。

旧实例退出仍由进程控制器核对真实子进程退出状态，独立签名会话由显式epoch接管；预检结果是检查时的局部资格，不是排他密钥所有权证明。健康资格不代替已上链提案和commit贡献证据。

阶段检查点为运行中的QTSOS保存HTTP存活/就绪报告和指标摘要。少于quorum和3+2分区期间，要求HTTP进程存活、RPC仍能读状态、验证者未就绪；恢复后再检查就绪和实际确认推进。报告新增 `preflightChecks`、`diagnosticSnapshots`，并将结果绑定到固定二进制及脚本哈希。

## 交易池日志

`run`默认在`node-dir/txpool/`持久保存交易池，与链数据库分离。`identity.json`绑定格式、chainId和创世哈希；`transactions/`为独立RocksDB。错误链身份、未知目录或日志结构损坏会拒绝打开。

每笔记录保存原始已签交易与最初入池的Unix毫秒时间。新增交易先同步WAL再返回成功或广播；同nonce替换将旧交易删除与新交易插入放在同一个WriteBatch。重验清理同样先同步删除，再更新内存。写入结果不确定时拒绝继续修改，要求重启确认磁盘结果。

启动时重新解码签名交易、按发送者/nonce顺序检查当前状态及本地限额，清理已确认、过期、余额不足或不再符合准入策略的交易。降低限额时优先恢复较小nonce的交易。停机时间计入原有TTL；重启不会延长有效期。时钟倒退造成记录时间位于未来时，记录会被丢弃，避免无限延期。交易池不是资产账本；交易被清理不改变已经提交的链状态。

链提交和交易池清理使用不同数据库，不能宣称跨库原子提交。如果区块已经提交、进程在清理交易池前退出，下一次恢复按已提交nonce重新剔除这些交易。恢复后的有效交易可通过已有P2P池查询/传播机制重新提供给其他节点。

默认有效池上限为4096笔/64MiB，单笔8MiB、每账户64笔、1小时TTL。可配置上限另受65536笔/256MiB、单笔8MiB的硬恢复预算约束。大交易运行配置见[大块传输](large-transport.zh-CN.md)。内存构造器`TransactionPool::new`保留供嵌入和测试使用，正常节点使用`TransactionPool::open`。

## 复现

准备Rust构建环境、官方Besu26.2.0及支持它的Java运行时。为每次完整运行选择一个新的空目录，保留二进制副本以绑定验收结果与实际构建：

```sh
cargo build -p qtsos-node --release --locked --bin qtsos --example shieldbft-fixture
./target/release/examples/shieldbft-fixture /tmp/qtsos-takeover-new
cp target/release/qtsos /tmp/qtsos-takeover-new/qtsos-under-test
PYTHONPYCACHEPREFIX=/tmp/qtsos-python-cache /usr/bin/python3 tools/interop/takeover.py \
  --binary /tmp/qtsos-takeover-new/qtsos-under-test \
  --besu-bin /absolute/path/besu-26.2.0/bin/besu \
  --java-home /absolute/path/jdk/Contents/Home \
  --test-root /tmp/qtsos-takeover-new \
  --output /tmp/qtsos-takeover-new/report.json
```

默认RPC端口18800–18814，P2P端口31600–31614；启动前检查这些端口均空闲。可用`--rpc-base`和`--p2p-base`选择不重叠范围。Besu显式关闭发现和NAT、清空bootnodes，并将`p2p-interface`绑定127.0.0.1；仅设置用于通告的`p2p-host`不能证明监听范围。

脚本维护阶段报告、进程退出记录、工作负载交易和区块摘要。失败也保留日志与报告，并停止自己创建的子进程。成功要求报告`state=complete`、无失败case、`ownedProcessesStopped=true`且`remainingListeningPorts=[]`。报告不能替代长期容量、硬件掉电、任意时序拜占庭故障或真实服务器部署验收。

## 本轮结果

[完整阶段报告](test-results/takeover-local.json)记录13项全部通过，验证者集合在各阶段均为原来的五个身份。后台持续负载95笔；加上初始合约/转账样本及故障恢复交易，独立Besu从五个QTSOS同步0–131块并核对105笔交易收据和日志。五份QTSOS库均通过停机审计。所有子进程退出、30个测试端口关闭。固定二进制SHA256为`e7e3298103fbd9cbfed12c37671a87421558dd59d2711b6c11450b7218daa451`。

[汇总报告](test-results/takeover-validation.json)另记录工作区77项和上游RLPx6项通过、Clippy/格式/构建检查，以及一次Besu启动RPC超时的中间失败和最终复验。分区测试通过进程重启及静态peer分组实现，尚未覆盖任意在途消息时刻的动态网络故障；没有新增跨机器签名器保护或密码算法。

## 统一预检与观测验收结果

2026-11-28 使用SHA256 `fe05402b4ae222f3b6c7edc94cb9fbf56f8da9967b785bb3e18c12fb17b86d67` 的最新默认构建，独立签名模式14阶段全部通过。六次进入QTSOS验证者角色分别完成warmup与validator两阶段预检，共12次；错误检查点6次均被拒绝。41份健康/指标快照中，33份验证者就绪、8份在3/5或3+2静态分区中未就绪，同时进程存活和状态RPC仍可用。实际检查点、运行规则与签名器epoch记录在[完整报告](test-results/health-takeover-local.json)。

独立Besu26.2.0仅连接五个QTSOS，重放0–132块并比较101笔交易的收据和日志；持续负载91笔。所有五份QTSOS数据库均通过停机后的证书、收据和当前状态根审计。95项完整工作区测试、5项最终诊断回归、7项实际二进制WebSocket冒烟与清理核对见[汇总](test-results/health-validation.json)。全部测试服务已停止，没有本轮残留监听端口或签名器socket。
