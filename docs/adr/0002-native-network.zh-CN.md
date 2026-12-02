# 独立eth会话复用固定Reth RLPx传输

状态：accepted。日期：2026-11-27。

QTSOS复用Reth提交 `6f8e7258f4733279080e4bd8345ce50538a40d6e` 的ECIES/RLPx传输，保留其许可证、来源摘要与原测试；自行实现eth/68会话、同步、交易池和RPC。这样可复用经过互操作验证的加密协议，同时保留QBFT特殊区块哈希、独立执行和自有存储，避免引入默认PoS节点模型。

首版通过静态enode和明确网络ID连接，不依赖上游RPC或Besu数据目录。UDP发现、snap和主动QBFT另行实现；具体支持范围以[网络说明](../qtsos-network-rpc.zh-CN.md)为准。
