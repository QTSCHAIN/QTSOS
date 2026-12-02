# 从创世离线重执行与 Besu 差分

`qtsos replay` 只读取本地 genesis 和连续 RLP 区块文件，从 genesis allocation 建立全新状态，逐块验证 QBFT 证书并重新执行全部交易。输入不包含可信状态快照，命令不建立网络连接。它与 `audit` 不同：`audit` 重验历史证书、存储收据和当前状态；`replay` 会重新计算每个历史区块的执行结果。

```sh
./target/release/qtsos replay \
  --genesis /absolute/path/genesis.json \
  --blocks /absolute/path/history.rlp \
  --chain-dir /absolute/path/new-qtsos-data \
  --expected-head-number 30009 \
  --expected-head-hash 0x_REPLACE_WITH_EXPECTED_32_BYTE_HASH \
  > /absolute/path/replay-report.json
```

目标高度和哈希必须由待验收历史的固定检查点提供。文件必须从匹配配置的第 0 块开始，按高度连续包含目标块，且目标块之后立即 EOF。缺尾、尾部多块、错误目标、截断或非规范 RLP 均失败；正常 EOF 不等于完整历史。全部成功后才将临时数据库移入新输出目录，拒绝覆盖任何已有路径，失败不会留下可用的半截输出库。进程被强行终止时可能留下 `.qtsos-replay-*` 临时目录，需要确认无进程使用后清理。

输入为 Besu `blocks export --format=RLP` 的连续区块列表编码，包含 genesis。Besu 的 `--end-block` 是排他边界：导出到高度 N，使用 `--start-block=0 --end-block=N+1`。对原数据库导出前应停止其写进程或使用一致副本；本命令不直接打开 Besu 数据库。执行时逐块检查父链、QBFT、投票、epoch、交易根、London base fee、交易有效性、Gas、状态根、收据根和 logs bloom。

默认单块预算 256 MiB，输入总预算 64 GiB，可通过 `--max-block-bytes` 和 `--max-source-bytes` 显式调整；单块预算最多 1 GiB。RLP 长度在分配内存前检查，一次只保留当前块及执行状态。预算拒绝属于本地资源限制，不表示该区块违反共识。底层规范 RLP 解码仍有深度和 item 数保护；此命令不移除这些保护。报告包含消费字节数、SHA-256、实际目标、区块和交易数量、最大区块及交易尺寸，供重复运行比较。输入文件以只读方式打开，运行中发现长度或修改时间变化会失败；应使用不可变的一致导出文件。

## 本地固定规则验收

`history-fixture` 使用公开固定测试密钥及独立 chainId/networkId **188868**。原规则 profile 保留用户原配置的 Berlin/London 从 0 生效、7 亿 Gas 上限、2147483647 合约大小、3 秒区块间隔、30000 epoch、10 秒超时及固定收益地址 `0x...1000`。仅替换本地链身份、验证者与测试初始资金。原配置把 `baseFeePerGas` 放在 `config` 中；该形态保留，双方第 0 块使用 London 默认初始 base fee，实际值也受 genesis 区块比较约束。

生成器构造带真实测试签名的完整历史，采用历史时间戳，因而无需等待 30000 个实时出块周期。它会删除自己的临时 producer 库，保留区块流。参考流程是：

1. 本地 Besu 26.2.0 离线 `blocks import`，不使用跳过校验参数。
2. Besu 导出全部历史，与原始区块流做 SHA-256 比较，覆盖每个区块头和交易体。
3. QTSOS 从创世重新执行 Besu 导出的流，校验全部执行承诺。
4. 启动两个无外部 peer 的普通本地节点，只在 loopback RPC 比较全部测试交易收据/日志、最终账户余额/nonce/代码/存储及 epoch 附近验证者集合。
5. 双方拒绝重新签名的错误状态根、收据根、bloom、Gas、base fee、区块间隔以及非法交易历史。

主要有效样本包括三种交易 envelope、24 MiB 非零 calldata、大于 16 MiB 的区块、超过 target 的 Gas、恰好耗尽 7 亿块 Gas、合约代码 24575/24576/24577 字节以及更大合约、存储清除退款、日志和 revert。第 29998/29999 块积累两票，第 30000 块重置；第 30001–30003 块重新投票，之后加入/移除验证者，比较后续认证集合。另一个 profile 将合约大小设为 65536，覆盖 65535/65536/65537 的精确边界。

原配置的 2147483647 字节合约上限无法在单块 7 亿 Gas 下通过创建交易触及：仅代码存储就要至少 `200 × code_bytes` Gas，尚未计入 intrinsic、initcode 执行和内存。测试不申请 2 GiB 内存来虚构该边界已可执行；使用较大的可执行代码、Gas 耗尽和缩小配置的精确边界共同验证规则。

```sh
CARGO_HOME=/private/tmp/revm-client-cargo-home CXXFLAGS=-g0 CARGO_BUILD_JOBS=2 \
  cargo build -p qtsos-node --release --locked --offline --bin qtsos --example history-fixture

/usr/bin/python3 tools/interop/history_replay.py \
  --qtsos "$PWD/target/release/qtsos" \
  --generator "$PWD/target/release/examples/history-fixture" \
  --besu-bin /absolute/path/besu-26.2.0/bin/besu \
  --java-home /absolute/path/jdk/Contents/Home \
  --root /private/tmp/qtsos-history-NEW_RUN \
  --report "$PWD/docs/test-results/offline-history-local.json"
```

根目录必须不存在。脚本不接受外部 RPC 或 enode，关闭发现和 bootnodes，使用 loopback、固定测试 networkId、公开非验证者 reader key；结束和异常都终止自己启动的进程。日志和失败用例保存在该次根目录。测试链全历史通过只证明这些配置和样本，没有验证原链真实历史，不代表 P2P、QBFT 消息和 RPC 已能运输任意大小的合法区块；它们各自仍有独立资源预算。

修复客户端后的重复差分可使用 `--reuse-besu-reference`，只复用本次可信本地运行已导出且与源流逐字节一致的 Besu 参考。它不会重跑参考的已完成导入，并在报告中标记 `besuReferenceReused`；QTSOS 的 `reexecuted` 输出目录仍必须不存在，仍从创世重新执行，不能续接旧的 QTSOS 检查点。应先将旧客户端输出和日志移到单独目录保留。默认流程要求全新根目录。

合约大小反例也检查 RPC 表示：创建合约失败时，Besu 的收据仍返回推导出的 `contractAddress`，QTSOS 保持同一语义；`status=0x0` 和实际代码才表示部署失败。地址字段本身不能证明合约已创建。

## 本轮结果

固定默认客户端 SHA-256 为 `340cdea628ad560de33f6ad9ad471f60edc26a133c6ab0147ae0df0555ad7326`，已安装到本机 `target/debug/qtsos` 与 `target/release/qtsos`。两者均为默认独立构建，未开启可选 Besu 数据库导入工具。

| 验收 | 结果 |
| --- | --- |
| 原规则历史 | 0–30009，共30010块；全部canonical区块字节一致，QTSOS从创世重新执行 |
| 原规则交易/状态 | 18笔收据、Gas、日志及最终余额/nonce/代码/存储一致 |
| 实际epoch | 29998–30009旧票重置、重新投票、加入及移除；11个验证者集合检查点一致 |
| 合约65536 profile | 4块、3笔收据及65535/65536/65537代码大小结果一致 |
| 非法历史 | 12组双方在区块验证阶段拒绝 |
| 自动化 | 全工作区all-features/release 98项通过；严格Clippy、格式和Python语法通过 |
| 清理 | 最终脚本4个RPC节点已退出，含先前pilot在内的12个测试端口均关闭 |

大交易为25165945字节，最大区块25166955字节；24 MiB非零calldata样本耗402674184 Gas，精确块Gas耗尽样本为700000000；3 MiB runtime部署耗661245906 Gas，3500000字节runtime创建因Gas耗尽失败。原规则输入流62869803字节，SHA-256为 `58138f61c5d8946ca51650b3287488ad4214cce30af9d30f5560cd46d44f3783`。

首次参考导入确实由Besu从创世执行到30009，之后发现并修复失败CREATE的RPC地址字段。最终默认构建重新从创世执行同一份Besu导出，复用已完成的Besu参考；合约边界profile单独重新导入执行。报告明确记录该复用，修复前失败日志与报告保留，没有把旧QTSOS检查点用于最终重执行。

证据见[汇总](test-results/offline-history-validation.json)、[完整差分](test-results/offline-history-local.json)、[工作区回归](test-results/offline-history-workspace.log)和[Clippy](test-results/offline-history-clippy.log)。本轮没有连接现网，也没有重新执行原链真实历史。
