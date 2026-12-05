# 独立签名器、实例接管和日志恢复

原始阶段日期：2026-11-28。本文的原始验收记录保留当时版本与范围。2026-12-06 新增独立本地混合共识配置，签名器内部产生传统签名和 ML-DSA-65 见证，保留原有 fencing、防双签、prepared 锁和双库回退锚点；详见[混合共识说明](hybrid-consensus.md)。所有验证仍在本地完成，不连接现网。

## 运行模型

`qtsos signer serve`是独立进程。验证者keystore和解密密码只交给此进程；使用独立签名器的节点仅接收Unix socket路径和实例凭据，不加载验证者私钥，也不会在签名器失联时回退到本地密钥。

共识签名只接受受约束的QBFT提案、Prepare、Commit和RoundChange。签名器校验链身份、已最终确认区块头、验证者变更、当前高度/轮次、提案及准备证明，并保存当前签名记录和prepared状态。Commit内部seal与消息签名均在签名器中产生，没有任意hash签名或私钥导出入口。EVM执行仍由节点承担，签名器不重复执行全部交易。

为保持Besu互操作，验证者的RLPx公钥保持不变。静态ECDH运算委托给签名器，节点只保留传输所需的临时密钥和会话状态。普通节点预同步留下的随机`p2p-key`可以保留，它不是验证者私钥；独立签名模式不加载它。

外部接口为签名器CLI、私有Unix socket和节点的`--validator-signer-*`选项。测试通过这些接口检查签名、接管、备份、恢复及真实P2P/出块，使用固定公开测试密钥和独立临时目录。

## 单实例授权与接管

每个验证者使用一个签名权威及一个独立保留的锚点。签名权威通过随机凭据、单调递增epoch和仅存于客户端内存的进程随机数，绑定一个运行实例。服务端仅保存凭据和进程随机数的hash。

- 同一凭据在两个不同进程挂接时，第二个进程被拒绝；复制节点目录或凭据文件不会取得第二份并行签名会话。
- `handover`必须给出预期旧epoch，持久保存新epoch后才返回新凭据。旧实例的后续请求全部被拒绝，包括读取旧签名的重试。
- 已记录的签名、当前高度/轮次、prepared状态和已批准提案不会因换实例而重置。新实例不能对同一高度/轮次/消息类型签署冲突内容。
- 节点进程重启后使用新的进程随机数，因此也需要管理员授予新epoch；不会自动抢占一个仍被视为有效的旧会话。
- 签名器进程重启保留原会话hash。仍在运行的合法节点可以继续使用原会话，旧服务副本不能同时打开同一锚点。

新节点启动时核对链配置及签名器的已确认链头。链数据库落后或同高度冲突时拒绝进入验证者模式；先以普通节点追赶再接管。签名器失联、代次过期或持久化结果不确定时，节点停止签名并退出运行，不自动降低保护要求。

验证者还可使用 `qtsos doctor --phase validator --require-independent-signer`进行只读预检：核对指定链、运行规则和参考检查点，并实际查询当前签名会话的授权。健康报告和指标显示当前epoch及最近检查结果。预检不产生签名、不转移授权；先停止旧进程和执行显式handover的流程保持不变。参数和阶段定义见[网络/RPC说明](qtsos-network-rpc.zh-CN.md)。

## 双份持久状态与备份

主目录保存`signing.db`，另一个不嵌套的私有目录保存`guard.db`锚点。目录须为0700，控制socket和输出凭据/备份为0600。一次操作先同步写入锚点，再同步写入主库，完成后才释放签名或确认管理操作。

锚点保存完整的最新防双签状态，不只是一个计数。主库写入中断、主目录丢失或被旧副本替换时，可依据保留锚点修复或重建主库，保留最新epoch、签名高水位和prepared状态。主库比锚点更新、同revision内容不同、链身份错误或锚点缺失时拒绝启动。

备份包含恢复防双签所需的当前状态、链头与验证者快照、prepared证明及当前窗口的签名记录。它不是所有历史签名消息的永久归档，也不包含验证者私钥、管理员token、实例token或原始进程随机数。完整链历史和执行状态审计仍由节点数据库提供。

`backup`可在线导出一致快照；`restore`只允许离线执行，并要求备份与当前保留锚点完全一致。旧备份、篡改备份、不同权威备份不能降低高水位或授权epoch。验证者继续出块或授权改变后，旧快照只能用作历史证据；主库恢复应以最新锚点为准。

建议先停止验证者，再授予一个不启动客户端的停放epoch、导出备份，最后停止签名器。不要为恢复旧备份删除锚点。主库损坏时保留损坏目录作排查，使用新的空主目录及原锚点恢复。管理操作超时或凭据输出失败时，先查询当前epoch，再明确授予新的epoch，不能假定操作已回滚。

需要分别保管验证者keystore及密码、管理员token和独立锚点。实例凭据可以通过新epoch重新授予；保护状态备份不能替代上述材料，也不能从hash反推出丢失的管理员token。

## 命令示例

以下路径仅作本地测试示例，genesis和公开测试keystore由`shieldbft-fixture`生成。初始化拒绝覆盖既有权威，输出文件也不覆盖已有文件。

```sh
./target/release/qtsos signer init \
  --genesis /tmp/qts-test/genesis.json \
  --signer-dir /tmp/qts-signer-a --anchor-dir /tmp/qts-anchor-a \
  --keystore /tmp/qts-test/validator-0.json --password-file /tmp/qts-test/password \
  --admin-token-out /tmp/qts-test/signer-admin.token

# 在独立终端运行；不向节点提供下列keystore/password参数。
./target/release/qtsos signer serve \
  --genesis /tmp/qts-test/genesis.json \
  --signer-dir /tmp/qts-signer-a --anchor-dir /tmp/qts-anchor-a \
  --keystore /tmp/qts-test/validator-0.json --password-file /tmp/qts-test/password

./target/release/qtsos signer status \
  --socket /tmp/qts-signer-a/control.sock --admin-token-file /tmp/qts-test/signer-admin.token

./target/release/qtsos signer handover \
  --socket /tmp/qts-signer-a/control.sock --admin-token-file /tmp/qts-test/signer-admin.token \
  --expected-epoch 0 --instance-id validator-a --credentials-out /tmp/qts-test/validator-a.lease.json

./target/release/qtsos run \
  --genesis /tmp/qts-test/genesis.json --chain-dir /tmp/qts-node-a/chain --node-dir /tmp/qts-node-a/network \
  --network-id 188868 --p2p-listen 127.0.0.1:31500 --http-listen 127.0.0.1:18700 \
  --validator-signer-socket /tmp/qts-signer-a/control.sock \
  --validator-signer-credentials /tmp/qts-test/validator-a.lease.json --qbft-vote-rpc
```

五验证者fixture仍需配置其他本地peer才能达到quorum；自动化脚本会完成所有连接。节点参数禁止混用独立签名器和`--validator-keystore`。

```sh
# 先停止验证者，签名器保持运行；预期epoch取status的实际值。
./target/release/qtsos signer handover \
  --socket /tmp/qts-signer-a/control.sock --admin-token-file /tmp/qts-test/signer-admin.token \
  --expected-epoch 1 --instance-id parked --credentials-out /tmp/qts-test/parked.lease.json
./target/release/qtsos signer backup \
  --socket /tmp/qts-signer-a/control.sock --admin-token-file /tmp/qts-test/signer-admin.token \
  --out /tmp/qts-test/signer-current.backup.json

# 再停止签名器。使用原锚点和新的空主目录恢复，之后serve改用此目录。
./target/release/qtsos signer restore \
  --genesis /tmp/qts-test/genesis.json \
  --signer-dir /tmp/qts-signer-a-restored --anchor-dir /tmp/qts-anchor-a \
  --backup /tmp/qts-test/signer-current.backup.json
```

## 本地自动验收

沿用[本地接管](local-takeover.zh-CN.md)准备独立fixture和固定二进制副本，加入`--independent-signers`：

```sh
PYTHONPYCACHEPREFIX=/tmp/qtsos-python-cache /usr/bin/python3 tools/interop/takeover.py \
  --independent-signers --binary /tmp/qts-test/qtsos-under-test \
  --besu-bin /absolute/path/besu-26.2.0/bin/besu --java-home /absolute/path/jdk/Contents/Home \
  --test-root /tmp/qts-test --output /tmp/qts-test/signer-takeover.json
```

脚本为五个验证者分别运行独立签名器，逐台从Besu接管，并在每次重启或再次接管前授予新epoch。回退Besu前撤销旧QTSOS会话，按原流程等待确认高度前进和追赶；另验证在线恢复拒绝、旧备份拒绝、当前备份离线恢复及恢复后出块。所有节点、签名器和socket均纳入退出清理。

## 保护范围

跨实例保护适用于共用同一签名权威/保留锚点的受控客户端，本轮通信为本地Unix socket。它不等于分布式高可用签名集群或硬件防回滚。节点和签名器的操作系统权限隔离、硬件计数器/HSM以及跨服务器认证传输尚未实施。

如果私钥、主库和锚点全部被复制并独立回滚，纯软件不能识别两个完整副本。持有私钥的未修改Besu或本地密钥模式也不遵守签名器epoch；回退必须停掉旧进程并遵守接管流程。已发布签名和既有传输会话不能被追溯撤销。原始阶段没有密码算法升级。后续混合配置的算法集成与限制见[混合共识说明](hybrid-consensus.md)，仍无生产安全审计结论。

## 本轮验收

[签名器汇总](test-results/signer-validation.json)及[逐阶段报告](test-results/signer-takeover-local.json)记录最终工作区82项、其中5项签名器集成、上游RLPx6项以及独立签名模式14阶段全部通过。五台验证者逐台接管、回退及各次重启共产生22次持久epoch变更；独立Besu重放0–131块、核对97笔交易收据和日志。所有测试子进程、30个TCP测试端口和Unix控制socket均已清理。

集成覆盖复制凭据的第二进程被拒绝、运行中旧实例被fence、跨实例冲突签名拒绝、prepared/签名继承、旧备份/篡改备份拒绝、旧主库前向修复、主目录丢失重建、锚点缺失/回退拒绝和旧链状态拒签。20块历史接入回归覆盖了首次混合验收发现的macOS大帧IPC问题，显式设置接收连接为阻塞模式并保留超时后通过复验。

未提交prepared证书的确定性IPC用例验证：签名器SIGKILL重启及换实例后准备证明仍保留，清空prepared状态和剥离RoundChange准备信息均被拒绝；新轮次中冲突提案被拒绝，保留最高prepared值的提案可以签署。
