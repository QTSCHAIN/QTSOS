# 历史同步与差分验证

当前开发仍仅使用本地隔离链，未授权重新连接现网。当前能力与后续顺序见[开发清单](../../docs/development-status.md)；本目录下历史同步命令仅为工具参考。

混合认证验收：`python3 tools/verify/hybrid_auth_local.py` 验证离线密钥、绑定、见证与普通链兼容性。第二阶段使用 `python3 tools/verify/hybrid_chain_local.py --previous PATH`：仅在 loopback 独立创世链验证强制交易见证、付费登记/轮换、见证池恢复、原生 P2P 区块重执行及旧版本普通链同库审计；程序结束会关闭自有服务并检查端口。第二阶段交易配置的共识签名仍为传统签名，待处理见证不广播，需直接提交到验证者；不代表现网启用。见[链规则与限制](../../docs/hybrid-chain.md)和[离线协议](../../docs/hybrid-authentication.md)。

混合共识验收：`python3 tools/verify/hybrid_consensus_local.py --previous PATH` 使用独立新创世、五个本地验证者、五个独立签名器和一个原生同步节点，验证双重认证出块、交易执行、离线一个验证者时的轮次切换、六库区块/收据一致及锚点恢复后继续出块。签名器和节点均纳入退出清理，浏览器不参与；详见[共识配置与恢复](../../docs/hybrid-consensus.md)。

访问列表验收：`python3 tools/verify/rpc_access_list_local.py` 使用已构建的默认客户端及 `interop-fixture`，仅启动 loopback 链 188868；可加 `--previous PATH` 检查旧可执行文件同库读取。格式检查运行 `python3 tools/verify/rpc_matrix.py --check` 与 `python3 tools/verify/development_status.py --check`。

`sync_history.py`负责一个普通QTSOS进程的生命周期；`differential.py`只读查询两个HTTP RPC，不发送交易、签名或管理请求。Python3仅需标准库。实际现网验证需要用户提供的peer和独立Besu只读RPC；脚本没有预置生产地址或密钥。

## 全历史同步

先构建release二进制。链目录若仍为v1，先按根README显式迁移并保留checkpoint备份。

```sh
cargo build -p qtsos-node --release --locked
python3 tools/verify/sync_history.py \
  --binary target/release/qtsos --genesis configs/chain-88868.genesis.json \
  --chain-dir .local/qtsos-chain --node-dir .local/qtsos-network \
  --network-id 88868 --peer "$QTSOS_PEER" --prune-state \
  --report .local/qtsos-history-sync.json
```

默认只监听loopback的P2P31305/RPC18547，以免与普通启动的30303/8545冲突。不能同时运行两个进程写同一chain目录。工具保留4 GiB可用空间，每10秒记录一次链头、近期速度和空间；连续300秒没有验证进度会停止并要求检查诊断。阈值可以用参数调整。

`--prune-state`保留当前状态可达Trie节点，周期性清理旧状态节点并独立核对root，全部历史区块和收据继续保存；需要保留旧状态Trie时省略该选项。修剪期间会暂停状态读写，空间回收取决于压缩完成。

首次取得peer头后固定目标高度及哈希，到达时核对本地对应块哈希，然后退出自有节点。进度文件只记录公开链状态；逐块日志被过滤，诊断日志限制约1 MiB。Ctrl-C会向自己的节点发送SIGINT并等待释放数据库。重复相同命令会复用报告中的目标，并核对链身份后从数据库接续。

`targetReached=true`只表示固定锚点之前的链已经同步和执行验证；它不表示追上了不断增长的最新头，也不表示RPC差分完成。报告刻意保留 `rpcDifferentialComplete=false`，须通过下述独立报告证明。

## 独立RPC差分

QTSOS普通节点保持运行，两个RPC都能查询目标区间时执行：

```sh
python3 tools/verify/differential.py \
  --qtsos http://127.0.0.1:8545 --besu "$BESU_READONLY_RPC" \
  --expected-chain-id 88868 --from-block 0 --to-block TARGET_HEIGHT \
  --report .local/besu-differential.json
```

脚本先核对链ID和创世哈希，再逐块核对哈希、父块、三种root、gas、时间、basefee、bloom与交易哈希列表，逐笔核对所有收据及日志。默认每批16条，限制32；只请求实际存在的共同高度，拒绝重定向及超过16 MiB的响应。结果不一致立即失败，不会返回成功。

每个成功批次原子保存区间末端高度/哈希。中断后用相同参数加 `--resume`；脚本重新向两端检查保存的锚点哈希，再继续。报告是本地可信运行记录，不是第三方签名证明；不要使用他人提供的报告代替自己验证。

可重复 `--state-address 0x...` 核对余额、nonce及代码。该差分脚本仍使用链头查询，要求其本地高度在查询期间保持固定；脚本发现变化会失败，记录单独的stateHeight，不能把它冒充任意历史状态审计。客户端本身已支持保留窗口内的历史状态，详见[历史状态说明](../../docs/state-history.md)。slot级完整验证由区块执行后的stateRoot核对以及离线全状态audit覆盖。

节点退出后可执行 `qtsos audit`，复核本地全部历史证书、存储收据及当前完整状态root。此命令不是重执行全部历史交易；完整执行发生于原生同步导入时。

## 本轮证据

- [修剪后0–3490差分](../../docs/test-results/storage-pruned-v04.json)：真实Besu重放、修剪、重启及完整区间RPC差分。
- [现网前829410块修剪/审计](../../docs/test-results/chain-88868-state-pruning-v04.json)：完整当前状态根和历史证书/收据复核通过；是前缀验证，不是全历史完成报告。


- [测试链0–1109差分](../../docs/test-results/storage-v04.json)：四笔legacy/type-1/type-2收据一致，另外检查合约账户状态；这是隔离链188868。
- [相同高度启动对照](../../docs/test-results/storage-startup-v04.json)：两个debug版本、同一5463块和状态，单次本机测量；记录了正常启动信任模型的变化，不是TPS或公网上线指标。
- 现网运行进度位于本机 `.local/qtsos-history-sync.json`，尚未完成时不能称为全历史验收。

离线容量诊断可运行 `cargo run -p qtsos-chain --release --example storage-sizes -- CHAIN_DIR`，只读扫描各类键的数量及逻辑字节。逻辑字节未压缩，与实际SST/文件系统占用不同。
