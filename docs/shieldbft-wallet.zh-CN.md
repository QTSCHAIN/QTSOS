# QTSOS 0.5：本地钱包、交易命令与主动QBFT

日期：2026-11-28。此版增加本地地址创建、导入、交易签名/提交，以及可显式启用的主动QBFT验证者。开发和联调仅使用链188868、loopback地址与公开测试密钥；未恢复现网88868同步，未操作现网五台服务器。

## 命令

```sh
# 密码文件须预先准备并限制为当前用户可读；命令不会显示密码或私钥。
chmod 600 /secure/password.txt
./target/release/qtsos wallet new \
  --keystore /secure/account.json --password-file /secure/password.txt
./target/release/qtsos wallet address \
  --keystore /secure/account.json --password-file /secure/password.txt

# 从已有原始私钥文件导入加密keystore，不覆盖已有文件。
./target/release/qtsos wallet import \
  --private-key-file /secure/existing.key \
  --keystore /secure/imported.json --password-file /secure/password.txt

# 离线签名：不访问RPC、不广播。--out保存含raw/hash/from的JSON。
./target/release/qtsos tx sign \
  --keystore /secure/account.json --password-file /secure/password.txt \
  --transaction /secure/transaction.json --out /secure/signed.json

# 显式提交；先核对RPC chainId并校验交易，再核对返回hash。
./target/release/qtsos tx send \
  --rpc http://127.0.0.1:8545 --file /secure/signed.json
```

交易JSON须明确给出chainId、nonce、gas和费用字段，支持十进制数或十六进制数量。示例为测试链188868的type-2转账，实际使用需填入该账户真实nonce、金额及目标地址：

```json
{
  "type": 2,
  "chainId": 188868,
  "nonce": 0,
  "gas": 21000,
  "maxFeePerGas": "0xb2d05e00",
  "maxPriorityFeePerGas": "0x3b9aca00",
  "to": "0x0000000000000000000000000000000000000050",
  "value": "0x3039"
}
```

legacy/type-1使用gasPrice；type-1/type-2可携带accessList。部署合约时to为空或省略、data/input为init code。from若提供须与签名密钥一致；data/input冲突、混用费用字段、未知字段和不支持的类型均拒绝。离线签名不判断实时余额和nonce，提交入池后仍须等待收据确认；`submitted:true`不表示已经打包或执行成功。

密钥文件使用 [Web3 Secret Storage V3](https://ethereum.org/developers/docs/data-structures-and-encoding/web3-secret-storage/) 的AES-128-CTR、PBKDF2-HMAC-SHA256和Keccak MAC，密码派生/加密由固定版本RustCrypto实现。新文件使用600,000次PBKDF2、独立随机salt/IV及随机UUID；解密先核对MAC，再核对存储地址与解密密钥的对应关系。当前支持dklen=32、c在1–2,000,000内的PBKDF2 V3文件，scrypt等格式明确拒绝。不是HD/助记词钱包，也没有HTTP解锁/托管签名。

密码、原始私钥和keystore输入须为普通文件且不能向组或其他用户开放权限；拒绝symlink。输出使用create_new、0600权限和fsync，已有文件不覆盖。密码和派生密钥缓冲区在释放时清零；不宣称操作系统或整个进程内存都不留副本。已通过以太坊公开PBKDF2向量、独立k256三类交易签名对照、错误密码/地址、资源限制和CLI覆盖测试。

## 启动隔离验证者

普通`run`默认不签名；需要明确指定加密验证者keystore。验证者地址必须被链的验证者集合接纳，配置一个钱包不会自动获得出块资格。候选节点可以先启动、接收隔离链区块，在加入投票生效后开始参与。

```sh
./target/release/qtsos run \
  --genesis /tmp/test-chain/genesis.json \
  --chain-dir /tmp/test-chain/node-a/chain \
  --node-dir /tmp/test-chain/node-a/network \
  --network-id 188868 \
  --p2p-listen 127.0.0.1:31500 --http-listen 127.0.0.1:18700 \
  --validator-keystore /tmp/test-chain/validator-0.json \
  --validator-password-file /tmp/test-chain/password \
  --qbft-vote-rpc \
  --peer 'enode://其他测试验证者公钥@127.0.0.1:31502'
```

验证者模式的RLPx身份使用该keystore的公钥，与Besu验证者路由兼容；不会把解密后的验证者私钥写入p2p-key文件。普通非验证节点继续使用独立、持久化的p2p-key。不得同时运行使用同一验证者密钥的旧节点和新节点。

`--qbft-vote-rpc`显式启用本地管理，要求HTTP监听地址为loopback，非本机监听时启动即拒绝。未配置验证者、未启用本地管理或当前不在验证者集合时，写投票方法返回-32004。不要把开启管理接口的端口转发成公开服务。

```sh
./target/release/qtsos qbft validators --rpc http://127.0.0.1:18700 --block pending
./target/release/qtsos qbft vote --rpc http://127.0.0.1:18700 \
  --address 0x候选地址 --action add
./target/release/qtsos qbft pending-votes --rpc http://127.0.0.1:18700
./target/release/qtsos qbft discard-vote --rpc http://127.0.0.1:18700 --address 0x候选地址
# 移除使用相同vote命令、--action remove。
```

对应RPC为qbft_proposeValidatorVote、qbft_getPendingVotes和qbft_discardValidatorVote。返回true表示本地提案已持久保存；节点轮到提案时才会把有效投票写入区块，多数验证者的有效区块投票通过后集合才变化。不会重复写入本节点已被计数的同一投票，epoch块不写投票。本地提案在重启后保留，discard仅撤销本地后续提案，不抹去历史区块投票。

qtsos_status包含当前active/address/height/round、preparedRound、提案和Prepare/Commit/换轮计数。validatorSigning反映当前是否配置且处于验证者集合；不是在线性能或生产验收结论。qtsos_getBlockSigners按已保存块高返回round、验证者集合及commitSigners，便于核对实际提交签名。

## 共识与恢复

新增istanbul/100通道，与eth/68复用RLPx连接。消息编码参考 [Besu 26.2.0固定提交](https://github.com/besu-eth/besu/tree/e5e9ae21fb0655be1770cb69f68961a68f27d254/consensus/qbft-core)，自行实现有界解码、提案验证、Prepare/Commit、quorum、超时换轮、RC证书与最高prepared证明。

提案必须通过成员/提案者、height/round/父块/时间、vanity/nonce、London baseFee、交易根及完整REVM执行输出校验，之后才签Prepare。收集ceil(2N/3)个不同验证者的Prepare后签Commit，收集相同门槛的有效commit seals后经原子数据库导入。最高prepared值在换轮提案中保留；预先到达的未来轮次投票有界缓存，但不会凭这些投票跳过换轮证明。

每个node-dir内的qbft-journal使用独立RocksDB同步WAL。签名记录绑定genesis、chainId、签名地址、height/parent/round；相同height/round/type只能持久保存同一payload签名，写入成功后才广播。prepared块和证明、轮次及本地管理提案也持久化。重启会恢复并重发当前签名消息；链库落后于已签高度或父块不匹配时拒绝启动。签名日志和链库写入失败会停止进一步签名。

本节描述内嵌密钥兼容模式，必须保留链库与签名日志的对应关系。删除/回滚日志、复制私钥到另一份独立日志或跨机器同时使用同一密钥，超出这份本地日志的防双签保证。新增的[独立签名器](independent-signer.zh-CN.md)提供共享权威的跨实例fencing、独立保留锚点及保护状态备份恢复；HSM、硬件不可回滚计数器和分布式高可用仍未实现。

当前主动profile为London、区块头验证者、空ommers、零区块奖励，最多128验证者。单个共识消息受P2P预算约束，默认16711679字节；未来高度缓存最多128条且不超过总保留预算的一半，默认128 MiB，总保留预算默认256 MiB，轮次窗口64。本地选取最多512笔，默认提案目标9 MiB，并保留封装空间，按账户连续nonce、费用及区块gas预算构块。扩大容量及慢peer保护见[大块传输说明](large-transport.zh-CN.md)。尚未覆盖合约验证者、之后硬分叉或UDP发现。

## 隔离验收与复现

最终工作区all-features/release共74项自动化测试全部通过；Clippy、格式和Python语法检查通过。另对保留的0.4隔离数据库运行10项CLI检查，查询、导入、审计和修剪均通过。

Rust测试覆盖：单验证者签名交易出块；双节点加入/退出及签名日志重启；五验证者中首个提案者离线后的换轮、四票提交与三票停块；prepared后丢失远端Commit并换轮仍保留原值；签名日志的重复签名/身份变化/回滚拒绝；畸形提案不得触发本地签名；公开监听管理接口拒绝。

真实联调使用 **2个QTSOS + 3个官方Besu26.2.0**，两QTSOS均实际提案并进入commit证书，核对共同块哈希和三个root。六笔CLI签名交易覆盖legacy/type-1/type-2、CREATE、SSTORE/LOG及REVERT，收据、日志、余额和手续费一致。第六个QTSOS候选节点经多数投票加入并实际提交签名，再经投票退出。另验证验证者重启、一个掉线后继续、两个掉线后停止、恢复一个后继续。结果见 [0.5验收报告](test-results/active-shieldbft-v05.json)。

```sh
cargo test -p qtsos-node --test active_shieldbft --release --locked
cargo build -p qtsos-node --example shieldbft-fixture --bin qtsos --release --locked
./target/release/examples/shieldbft-fixture /tmp/qtsos-active-test-new
python3 tools/interop/active_shieldbft.py \
  --binary target/release/qtsos \
  --besu-bin /path/to/besu-26.2.0/bin/besu \
  --java-home /path/to/supported/jdk \
  --test-root /tmp/qtsos-active-test-new \
  --output /tmp/qtsos-active-test-new/report.json
```

生成器拒绝覆盖非空目录，脚本固定使用loopback和188868并核对fixture标记；自行管理测试子进程并在结束时停止。六个固定私钥是公开测试数据，不可用于真实资产或现网验证者。

本轮没有运行现网历史同步或生产节点切换。长期运行、分区/拜占庭/故障注入的系统覆盖、性能容量、独立协议与密码审查，以及五台实际服务器逐台接管/回退仍待完成。抗量子算法仍未实现；新命令和主动共识未改变现有ECDSA签名规则。
