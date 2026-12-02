# Besu 26.2.0 QBFT 实现核对

核查日期：2026-11-27。固定 commit：`e5e9ae21fb0655be1770cb69f68961a68f27d254`。本文供 Rust 第一版实现使用；只读取官方源码，没有取得现网 RPC 或 BONSAI 数据副本，也没有证明 Rust/Java 实现等价。

## 1. extraData 的字节级结构

`QbftExtraDataCodec` 编解码的结构为：

```text
RLP([
  vanity: bytes,
  validators: list<20-byte address>,
  vote: [] OR [recipient:20-byte address, polarity],
  round: integer scalar,
  seals: list<65-byte recoverable signature>
])
```

ADD 的 polarity 为单字节 `ff`（RLP 编码后是 `81ff`）；DROP 编码为 null/空 bytes（`80`）。DROP decoder 也可解析 size=1、内容 `00` 的值，因为它映射 `DROP_BYTE_VALUE=0`；但 encoder 总是写 null。round 0 为整数零的 RLP 空字节 `80`，不是单字节 `00`。

无 vote 的编码为空 list `c0`，不能与 DROP 的 `[recipient,80]` 混淆。编码字段顺序固定。genesis helper 填32字节零 vanity、给定 validators、空 vote、round 0、空 seals。

实际 decoder 最后调用 `leaveListLenient()`，且 BftExtraData 构造函数并不校验 vanity 长度。严格拒绝额外项或非32字节 vanity 的 Rust profile 可能比这条具体 Besu 解析路径更严格，必须明确记录并对真实历史做差分；不能只因规范常见示例而宣称完全等价。

来源：[QbftExtraDataCodec](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/qbft/src/main/java/org/hyperledger/besu/consensus/qbft/QbftExtraDataCodec.java)、[Vote 常量](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/Vote.java)、[BftExtraData](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/BftExtraData.java)

## 2. 三种不能混用的 header 表示

1. 原始 header RLP：包含实际 round 和所有 commit seals。
2. 链上 block hash：将 extraData 的 seals 置为空 list、round 归零，再对完整 header RLP 求 Keccak-256。
3. commit signing digest：将 seals 置为空 list，但保留实际 round，再对完整 header RLP 求 Keccak-256。

**number==0 特例**：`BftBlockHashing.serializeHeader` 原样保留 genesis.extraData，不应用上述 extraData 替换。即使常见 genesis 本来就是 round0、空seals，也应实现这个明确分支。

London header 为16项；nonce 是固定8字节写出，number/gas/timestamp/baseFee 等使用整数标量。改变 extraData 后需要重新计算该字段以及外围 list 的 RLP 长度，不能原地切除几段字节后求哈希。

来源：[BftBlockHashing](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/BftBlockHashing.java)、[BftBlockHeaderFunctions](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/BftBlockHeaderFunctions.java)、[BlockHeader.writeTo](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/core/BlockHeader.java)

## 3. seal 恢复和 quorum

每份 seal 为 `r[32] || s[32] || recId[1]`，严格65字节。r、s 取值必须 `1 <= value < curve_order`；recId 只允许0或1，不能按 Ethereum RPC 的 v=27/28 直接解释。

Besu 创建签名时做 low-S 规范化，但 `SECPSignature.decode` 和已查的 BFT 提交恢复路径没有额外拒绝 high-S。Rust 密码库若要求 low-S，可在恢复时以 s=n-s 且翻转 recovery parity 的数学等价形式处理，同时保留原始 seal 字节；不能因此擅自把原 header 的字节改写。

恢复公钥后，以未压缩公钥的64字节 x||y 求 Keccak、取末20字节得到地址。提交集合必须：

- 恢复成功，没有重复身份；同一人两份不同 seal 也拒绝。
- 所有提交者均属于 parent 后的有效验证者集合。
- 数量至少 `ceil(2*N/3)`；N=5 时是4。

来源：[SECPSignature](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/crypto/algorithms/src/main/java/org/hyperledger/besu/crypto/SECPSignature.java)、[AbstractSECP256 签名规范化](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/crypto/algorithms/src/main/java/org/hyperledger/besu/crypto/AbstractSECP256.java)、[提交校验](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/headervalidationrules/BftCommitSealsValidationRule.java)、[quorum](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/BftHelpers.java)

## 4. proposer、beneficiary 与验证者快照

`BftBlockInterface.getProposerOfBlock(header)` 返回 `header.coinbase`，投票者也由此确定。BftBlockCreator 明确将 coinbase 设为本机验证者地址；配置中的 `miningbeneficiary=0x...1000` 是独立的费用/奖励受益人计算，不能拿它要求所有 header.coinbase 等于1000。

已提交 header 的 `BftCoinbaseValidationRule` 只验证 coinbase 属于 parent 后的有效集合，不额外检查确定性的轮到顺序。实时提案的 proposer selector 是另一层：排序集合中 parent proposer 存在时，索引偏移为 `round + (changeEachBlock?1:0)`；parent proposer 已退出时，先取排序集合中第一个比其大的地址，无则首地址，再偏移round。不要把实时 proposer 的额外约束擅自放进历史导入校验器。

blockheader validator 模式中，每个 header.extraData.validators 必须升序、无重复，并精确等于 **parent block 之后**的有效集合。先用该集合验证当前块，之后才应用当前块的 vote。不能直接相信当前块自报的集合再数其自签 seals，否则失去成员准入的信任链。

contract 模式则要求 header.validators 和 vote 都为空，集合从合约状态取得。第一版未实现合约选择或 transition 时应明确报不支持，不能默认为空集合或继续按 header 模式。

来源：[BftBlockInterface](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/BftBlockInterface.java)、[BftBlockCreator](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/blockcreation/BftBlockCreator.java)、[BftProposerSelector](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/blockcreation/BftProposerSelector.java)、[validator 列表校验](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/headervalidationrules/BftValidatorsValidationRule.java)、[QBFT contract 分支](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/qbft/src/main/java/org/hyperledger/besu/consensus/qbft/headervalidationrules/QbftValidatorsValidationRule.java)

## 5. vote 状态转换

对每个 recipient 维护 ADD voter set 与 DROP voter set：

- 当前 voter 投ADD：加入ADD set，并从DROP set移除自己；DROP反之。
- 门槛 `floor(current_validator_count/2)+1`。
- ADD达到门槛：把recipient加入集合，并清除该recipient的两种未决票。
- DROP达到门槛：把recipient移出集合，清除该recipient的两种未决票，并从其他recipient的全部票集合中移除这个已退出的voter。
- 重复同向票由set去重。

已查header校验和VoteTally没有针对“ADD已有成员”或“DROP非成员”的独立拒绝/预过滤；仍按上述票集合逻辑处理。简单忽略这些票可能改变对该recipient其他未决票的撤销/清理行为。

epoch块的本块vote被忽略。`VoteTallyUpdater` 调用的 discardOutstandingVotes 单独看只清ADD；但实际 `VoteTallyCache.getValidatorsAfter(epochHeader)` 会 **新建 VoteTally(epochHeader.validators)**，所以正常epoch重建路径同时重置ADD/DROP集合。Rust按实际cache路径重新初始化全部票，不能只机械移植局部方法。

从数据库恢复快照可从受信任的最近epoch锚点开始，随后按顺序应用票；该锚点需要来自可信本地历史或已校验的链，不能仅信任远端返回的一份自报集合。直接从创世重建更明确但代价更高。

来源：[VoteTally](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/validator/blockbased/VoteTally.java)、[VoteTallyUpdater](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/validator/blockbased/VoteTallyUpdater.java)、[VoteTallyCache](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/validator/blockbased/VoteTallyCache.java)

## 6. 基础规则与当前实现范围

QBFT header factory 明确挂载：ancestry、gasUsed、gasLimit范围和delta、未来timestamp界、mixHash常量、difficulty=1、验证者列表、coinbase成员和commit seals。用户最小块间隔为3秒，因此 timestamp 至少parent+3；未来界参数为1秒。

gasLimit范围5000到Java Long.MAX_VALUE，且变化量必须严格小于 `parentGasLimit/1024`。London首分叉块的parent limit可能乘弹性系数；本链London从0启用，正常后续块不走首次弹性分支。

**避免把期待的规则误认为已挂载规则：**

- 创建器写nonce=0，但已查QBFT header factory没有单独nonce校验。
- BftVanityDataValidationRule类存在且要求32字节，但该factory没有挂载它。
- factory将baseFeeMarket传给gasLimit规则，但未挂载basefee数值递推校验；BaseBftProtocolScheduleBuilder替换header builder后，ProtocolSpecBuilder只构建指定规则，没有隐式追加London basefee规则。Rust若额外强制EIP1559递推，应标为更严格profile并做历史差分，不能直接声称所有Besu可接受输入等价。
- BFT body沿用MainnetBlockBodyValidator：最多2个ommers、必须唯一、匹配ommersHash并逐个验证，而不是显式要求为空。首版不支持时可明确拒绝非空ommers，声明支持范围。
- 完整body验证还比较交易根、收据根、stateRoot、gas及logsBloom。仅完成header与seal验证不是完整EVM执行验证。

来源：[QBFT header factory](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/qbft/src/main/java/org/hyperledger/besu/consensus/qbft/QbftBlockHeaderValidationRulesetFactory.java)、[BFT schedule builder](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/common/src/main/java/org/hyperledger/besu/consensus/common/bft/BaseBftProtocolScheduleBuilder.java)、[ProtocolSpecBuilder](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/mainnet/ProtocolSpecBuilder.java)、[BlockHeaderValidator](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/mainnet/BlockHeaderValidator.java)、[MainnetBlockBodyValidator](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/mainnet/MainnetBlockBodyValidator.java)

## 7. 原始区块 RPC 与磁盘 block body

`debug_getRawBlock` 在该版本确实存在。参数0按BlockParameter解析，可使用编号或tag，按编号定位区块后返回 `RLP.encode(block::writeTo).toString()`。首版按明确的块号请求，不假定这个参数接受任意blockHash。缺块返回JSON-RPC错误，不是空的有效区块。

完整区块编码为 `RLP([header, transactions, ommers, withdrawals?])`。磁盘BLOCK_BODY字段则为 `RLP([transactions, ommers, withdrawals?])`，不是完整区块，也不是重复包两层的list。London目标通常没有withdrawals；遇额外分叉字段应按配置支持或明确拒绝。

来源：[DebugGetRawBlock](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/api/src/main/java/org/hyperledger/besu/ethereum/api/jsonrpc/internal/methods/DebugGetRawBlock.java)、[Block.writeTo](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/core/Block.java)、[BlockBody wrapped encoding](https://github.com/besu-eth/besu/blob/e5e9ae21fb0655be1770cb69f68961a68f27d254/ethereum/core/src/main/java/org/hyperledger/besu/ethereum/core/BlockBody.java)

RPC运输可以作为第一轮下载/校验的实现范围，但不等于devp2p对等网络同步；也不等于验证者主动参与共识。客户端说明和命令输出需要标明该区别。

## 8. 优先测试向量

建议生成有固定测试私钥的本地向量，并与Java固定实现做独立对照：

- round0与非零round：链上hash相同的归一语义、commit摘要不同；genesis保持原extraData。
- 5成员4个不同有效seal通过，3个不足；重复身份、非成员、错digest、v=27、r/s零或越界拒绝。
- lowS与对应highS恢复同一身份；不把两份签名当两票。
- ADD/DROP反向撤票、重复票、刚好多数、删除voter时清理其他票、epoch清两组且忽略本块vote。
- proposer coinbase为验证者而miningbeneficiary不同；父proposer退出后的排序选择。
- malformed RLP、额外字段、截断签名、资源上限、混合body包装及不支持分叉都需明确错误。

这些是待实施/待独立对照的测试要求，不是已验证现网结果。
