# Rust 兼容客户端、混合抗量子签名与公链升级研究

研究日期：2026-11-14。本文为实施前研究，不代表已实现节点、已通过历史重放或已完成共识安全验证。下文把官方来源支持的事实与项目建议分开记录。

2026-11-27 更新：用户已把“直接读取现有 Besu data”明确为硬要求，并确认 Besu 26.2.0 / BONSAI v3。存储路线以 [BONSAI v3 直接读取方案](./besu-26.2-bonsai-v3-data-compat.zh-CN.md) 为准；不能用转换到独立 Reth 数据库或单纯历史重放替代原生读取。本文其余共识、公链与混合签名研究仍是后续设计范围。

用户随后明确：重构的核心目标是加入抗量子能力，希望在原消息签名之后添加 PQ 签名，并保留原有前置签名。因此先研究兼容 QBFT 上的传统/PQ 混合认证；自定义共识不是加入 PQ 签名的前提。后文多共识和公链开放保留为后续架构边界。

## 0. 保留旧签名后增加 PQ 签名：技术可行性与边界

### 0.1 可行的目标是定义混合签名协议

NIST FIPS 204 标准化了 ML-DSA；FIPS 205 标准化了基于哈希的 SLH-DSA。它们是算法标准，不包含 Besu/QBFT 的消息、身份注册、区块证书或升级规则。[FIPS 204](https://csrc.nist.gov/pubs/fips/204/final)、[FIPS 205](https://csrc.nist.gov/pubs/fips/205/final)

用户想法与“第二个签名绑定消息和第一个签名”的混合认证思路相近。2026-10-28 的个人 Internet-Draft `draft-prabel-cfrg-suf-hybrid-sigs-03` 描述了这种黑盒绑定构造。该文件仍为个人草案，未获 IETF 正式认可；其具体前缀、预哈希和第一签名输入也不同于 Besu 原协议，不能把本项目方案直接称作该草案的标准实现或直接继承其安全论证。[草案第 3 节](https://datatracker.ietf.org/doc/html/draft-prabel-cfrg-suf-hybrid-sigs-03#section-3)

本项目的待审查 profile 可保留：

```text
legacy_signature = Besu26.2.0_Sign(original_qbft_signing_input)

pq_transcript = CanonicalEncode(
  protocol_label, algorithm_id, chain_id, genesis_hash, fork_version,
  height, round, message_type, validator_identity, pq_key_version,
  original_unsigned_message, exact_legacy_signature
)

pq_signature = PQ_Sign(registered_pq_key, pq_transcript)

valid = Legacy_Verify(original_message, legacy_signature)
        AND PQ_Verify(registered_key_for_same_validator, pq_transcript, pq_signature)
```

这是协议设计示意，尚不是可部署规范。字段长度、序列化、算法标识、上下文、哈希选择、消息类型与 Besu 原有签名输入必须逐项固定。原 ECDSA 摘要、签名顺序和验证行为保持不变；PQ 层负责绑定新增域及完整语义，不能只签一个缺少链/高度/类型上下文的可复用消息哈希。

H 激活之后必须要求 AND 双验证；`ECDSA OR PQ` 会允许攻击者仅使用失效的传统分量绕过 PQ。不能因 PQ 字段缺失、未知算法或网络取回失败而自动降级。RFC 9955 明确讨论了移除 PQ 分量后把剩余传统签名提交给传统验证器的 stripping attack，并区分向后兼容与混合认证目标。[RFC 9955](https://www.ietf.org/ietf-ftp/rfc/rfc9955.html)

### 0.2 编码与旧 Besu 的兼容范围

“旧签名不变”不等于“消息尾部追加任意字节能被旧 Besu 接受”。共识消息有固定 RLP/协议编码，旧解码器可能因多余项或长度不符拒绝。新 profile 应评估独立版本 envelope 或 detached sidecar；两者均为本项目新规范提案，尚未证明互操作。

兼容阶段可以继续发送原始 Besu 消息，PQ 节点通过另外协商的能力接收绑定证明；H 后新节点必须把 PQ 证明设为有效性条件。未经修改的 Besu 26.2.0 不会因为收到附加证明而主动强制验证 PQ。因此可以保留旧区块和前置签名，不能同时声称旧二进制具有同样的抗量子安全保障。H 后承担验证/终局判断职责的节点应升级到执行同一混合策略的软件。

### 0.3 必须保护永久提交证据与同步路径

只给实时 P2P 消息加 PQ 签名不足以让新节点或离线恢复节点验证历史。H 后每个提交区块必须有持久化的 PQ quorum 证书，并在导入、全同步、快照恢复、重放和对外提供终局证据时强制校验。

证书应按同一验证者身份配对传统提交签名/commit seal 与 PQ 证明，再按明确的验证者集合和 quorum 规则计数；同时绑定 Besu 定义的提交目标、轮次和密钥版本。被签对象不能包含尚未收齐的最终证书本身，避免形成循环依赖。协议应明确防重复计票和消息/证书的唯一标识。

若选择不改变旧区块哈希的 detached sidecar，PQ 节点也必须能够定位、同步和验证 sidecar，缺失证书时不得确认区块；要定义可用性、数据保留、请求上限与故障恢复。sidecar 不可作为可被剥离的可选元数据。旧块格式保持只是历史兼容性质，不等于证明 PQ 规则已被共识强制执行。

### 0.4 密钥绑定、激活与历史信任

在 H 之前预注册 PQ 公钥，绑定原验证者身份、算法、密钥版本、生效与撤销高度，并使用新密钥的持有证明（PoP）以及明确的现有权限授权。消息不能自行携带任意 PQ 公钥并通过自签就获得验证者身份。

注册、轮换和恢复授权需要 PQ 安全设计：进入强制阶段后，仅凭可能被攻破的旧 ECDSA 密钥不应能够替换已绑定 PQ 密钥。应保存历史密钥供对应高度证书验证，定义双钥轮换和撤销语义。普通 ML-DSA/SLH-DSA 签名不自动提供密钥泄露后的前向安全性，删除旧密钥也不能代替明确的追责和历史验证策略。

H 前纯传统签名历史不能通过给后续消息追加 PQ 签名而获得追溯保护。启动锚点、H-1 最终区块及其状态、初始可信 PQ 注册映射需要明确公开并验证；若未来攻击者已能伪造旧授权历史，新节点不能只凭那段伪造历史中的注册记录建立 PQ 信任。

### 0.5 可核实的大小与待测成本

已下载 NIST 官方 FIPS 204，抽取并目视核对印刷页 16（PDF 第 26 页）Table 2；category 来自印刷页 15 的 Table 1 与说明。下表为原始算法编码字节数，不含 envelope、旧签名、身份、证书索引或传输编码开销。算法的 category 不是整条链已经达到的安全等级。[FIPS 204 Tables 1-2](https://nvlpubs.nist.gov/nistpubs/FIPS/NIST.FIPS.204.pdf)

| 方案 | NIST category | 公钥字节 | 签名字节 | 项目定位 |
|---|---:|---:|---:|---|
| ML-DSA-44 | 2 | 1312 | 2420 | 可比较候选 |
| ML-DSA-65 | 3 | 1952 | 3309 | 首轮兼容与成本评估候选 |
| ML-DSA-87 | 5 | 2592 | 4627 | 更高 category 候选 |
| SLH-DSA-SHA2/SHAKE-192s | 3 | 48 | 16224 | 基于不同假设的对照候选 |

SLH-DSA 数值来自 FIPS 205 印刷页 43（PDF 第 53 页）Table 2。[FIPS 205 Table 2](https://nvlpubs.nist.gov/nistpubs/FIPS/NIST.FIPS.205.pdf) 本方案未定义可聚合签名，不应假设这些签名可直接按 BLS 方式聚合。以 q 份完整 ML-DSA-65 签名为例，仅签名字节就是 `3309 × q`，还未包括原签名与证书元数据。

本轮没有测量密钥生成、签名、验签、错误签名拒绝、内存、共识轮次延迟、同步速度或吞吐量，不据参数大小推断性能。依赖选择应验证官方测试向量、固定版本、实现审查、侧信道、随机数与跨实现结果；FIPS 204 官方页已有 2026-07-31 勘误提示，需纳入版本追踪。

### 0.6 抗量子范围必须逐层说明

第一版混合 QBFT 保护的是验证者共识认证与终局证据。它不会自动升级普通 EOA 的 ECDSA 交易授权、合约中的 ecrecover 管理权限、桥验证、治理签名、预言机、钱包恢复或网络握手。即使验证节点使用 PQ 证明，按原有规则有效的伪造 EOA 交易仍可能被执行。账户授权与资产迁移应列为独立后续协议，不能把“验证者混合签名”宣传成所有资产已经抗量子。

推荐额外门槛：先完成旧链兼容与原始字节测试，再完成注册/PoP 和混合 transcript 的跨语言测试向量；覆盖证明移除、旧签名或消息被替换、跨链/跨fork/跨round重放、错误密钥版本、重复投票、证书缺失、快照恢复与崩溃恢复；随后经过独立密码协议审查、性能测试与公开测试网，才设置强制激活高度。

## 已知范围与尚缺证据

用户提供的现网为 Besu 26.2.0、QBFT、chainId 88868；Berlin/London 从区块 0 启用；创世 gasLimit 为 700,000,000；contractSizeLimit 为 2,147,483,647；epochlength 为 30,000；最小出块间隔为 3 秒；初始 round timeout 为 10 秒。创世 extraData 中只有一个验证者不代表当前链头仍只有一个验证者。

现网的完整历史、链头实际参数、启动参数、当前验证者集合、隐私交易和插件情况尚未获取。此前已核对 baseFeePerGas 的配置层级问题；迁移应以实际第 0 块的值与哈希为准。不得为了整理配置文件而重建不同创世块。

## 1. REVM 与 Reth 可以复用到什么程度

REVM 是 EVM 执行库，可以提供交易执行和 EVM 扩展基础，并非包含 QBFT、同步、数据库、交易池和 RPC 的完整替代节点。[REVM 官方仓库](https://github.com/bluealloy/revm)

Reth SDK 允许组件复用和定制节点，公开列出的模块包括数据库、网络、交易池、执行、RPC 和共识。该能力支持评估复用范围，不证明默认可执行程序兼容 Besu 私有链。[Reth SDK](https://reth.rs/sdk/)

Reth 的共识组件文档侧重区块前后校验及链管理；NodeBuilder 的已查 rustdoc 还明确记录了默认启动流程对 Beacon 共识和 Ethereum Engine API 的假设。项目必须额外实现 QBFT 的主动提案、投票、锁定、换轮、提交和持久化恢复流程。[Reth 共识组件](https://reth.rs/sdk/node-components/consensus/)、[NodeBuilder 限制](https://reth.rs/docs/reth_node_builder/struct.NodeBuilder.html#limitations)

工程建议：先验证一个固定的 Reth/REVM/Alloy 版本组合，锁定 commit 与 Cargo.lock；按模块选择组件，不把多个最新版本直接拼接。此轮页面显示的 SDK 和 rustdoc 版本并不一致，正式实施必须以固定源码构建结果为准。第一轮集成应证明 London 规则、Besu 合约大小覆盖、QBFT 区块头、原始区块导入和原链哈希均可适配，再确定深度依赖 Reth 或只复用较底层 crate。

EEA QBFT 草案明确把消息二进制编码与验证者集合确定算法列为尚未覆盖的项目。因此“符合 QBFT 抽象算法”不足以证明 Besu 互操作；Besu 26.2.0 固定版本源码、官方测试和真实原始消息都需要成为兼容依据。[EEA QBFT 规范](https://hub.entethalliance.org/client-spec/qbft_spec.html)

## 2. 开放网络与开放验证者是不同交付

| 开放维度 | 可先保持 QBFT 的内容 | 额外机制 |
|---|---|---|
| 公众使用 | 公开交易入口、RPC、浏览器、钱包配置 | 限流、资源成本、交易池和服务可用性 |
| 公众运行节点 | 公开节点软件、链配置、发现和同步 | 数据可获得性、启动信任依据、开放 P2P 防滥用 |
| 公众成为验证者 | QBFT 可以使用动态批准地址集合 | 确定性准入、退出、经济约束、治理边界和安全分析 |

Besu 把 QBFT 定义为 PoA：批准的验证者轮流提案，并由验证者超多数提交。现有成员可以投票调整验证者集合；也可以使用合约提供验证者列表。这些功能并未自动提供安全的开放质押协议。[Besu QBFT](https://docs.besu-eth.org/private-networks/how-to/configure/consensus/qbft)

推论：公开 RPC 并保留受管理的验证者集合，可以是公开可访问的 PoA 网络；它与不依赖人工批准的 permissionless 验证者系统不是同一个产品承诺。项目应分别公布各阶段实际开放范围。

## 3. 质押合约为何不足以成为完整 PoS

Besu 支持在未来高度通过配置 transition，从 blockheader 验证者选择切换到 contract 模式。该机制可作为保留 QBFT 线协议的中间阶段，必须先确认 26.2.0 的具体支持、合约 ABI、查询状态和生效高度行为。当前文档要求协调更新配置与重启，不应宣称这种切换天然零停机。[Besu 验证者管理切换](https://docs.besu-eth.org/private-networks/how-to/configure/consensus/qbft#swap-validator-management-methods)

项目建议：质押注册、选出活动集合、共识投票权、奖励、罚没、退出、提款和治理需要分别建模。必须定义查询使用的确定性已提交状态，以及候选变更何时影响后续集合；不能让 RPC 缓存或各节点本地观察决定有效成员。

Ethereum 的开放 PoS 把验证者注册、激活队列、退出、有效余额、罚没、奖励和终局处理纳入协议状态转换。它是完整机制的参考实例，不意味着本项目应直接复制其算法或经济参数。[Ethereum 共识规范](https://github.com/ethereum/consensus-specs/blob/master/specs/phase0/beacon-chain.md)

项目仍需独立解决：

- 抗女巫准入与投票权绑定，避免同一资产或同一权利被多个地址重复计票。
- 新旧集合交接、成员 churn、退出等待及罚没证据可追责期。
- 双签的客观证据与验证规则；不能仅凭一个节点的“未收到消息”认定其他节点作恶。
- 离线/分区条件下的安全性与活性，以及奖励来源和成本的可持续性。
- 长时间离线节点和新节点的可信启动规则。Ethereum 弱主观性文档说明，已退出验证者可能参与伪造长程历史，近期检查点和提款期之间必须有配套约束。[弱主观性说明](https://ethereum.org/developers/docs/consensus-mechanisms/pos/weak-subjectivity/)

上述项目是设计清单，不是已被证明安全的自定义 PoS 协议。

## 4. “多共识兼容”应如何定义

建议在一个节点框架内支持三种能力：不同链配置选择不同共识；同一条链按确定高度/协议版本验证历史；未来在预定激活点切换到新规则。同一条链、同一高度的有效规则必须唯一。

例如 `0 <= h < H` 使用 `BesuQbftV1`，`h >= H` 使用经过发布的 `NewConsensusV1`。这只是路由示意，H 和新共识均尚未确定。协议版本应同时决定验证者集合、证书验证、提案与换轮逻辑、签名域、区块编码及网络能力，而不只是选择一个区块检查函数。

不能把 `valid_qbft(block) OR valid_new_consensus(block)` 当作兼容策略。两个证书体系各自成立并不自动保证跨体系 quorum 相交，可能分别接受冲突区块。若要联合共识，必须另外给出联合提交、锁定传播与交接协议，并验证其安全性。这是基于 BFT quorum/锁定机制的工程推论。[CometBFT 共识规范](https://github.com/cometbft/cometbft/blob/main/spec/consensus/consensus.md)、[HotStuff 原始论文](https://arxiv.org/abs/1803.05069)

## 5. 可以创造自己的共识，但创新范围影响验证成本

可以先创新候选者选择、活动委员会形成、提案调度、奖励分配和治理，再保留已研究的 BFT 安全核心。即使不改投票阶段，成员交接或权重改变仍可能改变安全假设，需要单独分析。

如果修改 quorum、投票权、锁定/解锁、换轮、提交条件或最终性，就属于安全核心变更。已有 QBFT、Tendermint、HotStuff 的安全结论不会自动迁移到修改版本；应先写清假设与状态机，再评估安全性和活性。[EEA QBFT](https://hub.entethalliance.org/client-spec/qbft_spec.html)、[Tendermint 原始论文](https://arxiv.org/abs/1807.04938)、[HotStuff 原始论文](https://arxiv.org/abs/1803.05069)

新协议最低应给出这些可审查内容：

1. 精确的故障模型：拜占庭权重上限、网络同步假设、数据可用性与密码学假设。
2. 消息与状态机：高度、轮次、投票步骤、锁定值、已准备/已提交证书、超时和恢复。
3. 唯一编码和签名域：绑定链身份/创世标识、fork/协议版本、高度、轮次、消息类型和被签内容；旧 QBFT 阶段必须保留原始 Besu 签名规则，不能追加字段破坏兼容。Ethereum 规范使用 fork 和消息类型参与 domain separation，可作为设计参考。[Ethereum 签名域](https://github.com/ethereum/consensus-specs/blob/master/specs/phase0/beacon-chain.md#get_domain)
4. 重配置规则：旧集合如何授权新集合、生效块如何产生证书，以及分区和并发成员变更如何处理。
5. 签名持久化：在签名对外释放前可靠持久化必要的防双签状态；恢复和切机不能回滚保护状态。CometBFT 提供具体的签名语义和本地状态实现参考。[签名规范](https://github.com/cometbft/cometbft/blob/main/spec/consensus/signing.md)、[FilePV 实现](https://github.com/cometbft/cometbft/blob/main/privval/file.go)
6. 可复现验证：模型检查、确定性模拟器、网络乱序/重复/延迟/分区、恶意提案者和崩溃恢复测试；再经过独立协议审查、公开测试网和针对性审计。测试通过是必要证据，不能代替协议安全论证。

## 6. 与原版 Besu 长期共存的边界

历史兼容与持续共识互操作要分别承诺。Rust 节点可以保留全部旧区块并从 H 高度启用新规则；未实现 H 后规则的原版 Besu 26.2.0 无法因此自动理解新签名、证书或投票权。

保留原 QBFT 区块/消息语义、仅使用其已支持的未来 transition 时，才有机会继续让原版 Besu 参与，且仍须同版本混跑测试。若采用不受其支持的新共识，验证节点需要升级到支持新规则的软件。改旧历史或用新创世导入状态不符合本项目保留原链的边界。

升级提案必须记录激活点 H、H-1 的最终区块、初始新集合来源、升级规则标识和各节点准备情况。H 后的已终局区块不能通过简单回滚软件和数据库当作不存在；回退方案需要在激活前定义。

## 推荐的实施门槛

- G0：锁定原链证据、版本依赖、PQ 威胁模型和协议规范。
- G1：原链全量历史重放，逐块哈希/根/收据一致。
- G2：Rust 非验证节点持续同步并通过 RPC 差分校验。
- G3：Besu/Rust 混合 QBFT 测试网通过故障与成员变更测试。
- G4：预同步后替换现有验证实例，完成恢复演练。
- G5：PQ 密钥注册、混合签名跨实现向量、影子验证、永久证书与离线同步测试通过审查，在明确的 H 强制双验证。
- G6：公开节点与交易服务，公开实际验证者权限和抗量子保护范围；经典兼容测试网可先行，但需准确标识当前状态。
- G7：新成员/质押/新共识作为独立协议升级，完成审查与测试网后另行激活。

本研究未确定发行量、质押门槛、奖励率、验证者数量上限、惩罚比例或主网上线日期，也未验证现网运行行为。
