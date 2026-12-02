# 独立Java参考样本

`GenerateBonsaiFixture.java` 是测试工具，要求JDK17。它使用Besu26.2.0相同版本的`rocksdbjni:9.7.3`创建LZ4 RocksDB，并使用Bouncy Castle 1.80 Keccak-256和独立RLP编码器计算用户提供配置的单账户创世状态。没有调用QTSOS Rust代码生成预期值。

此前已生成样本并用QTSOS的旧库工具读取，14个源文件及其SHA-256均未改变。0.2版需显式启用`besu-import`，命令统一为`besu-*`前缀。保留的独立字面量向量为`tests/fixtures/genesis-88868-java-reference.json`。

这是一份合成的区块0样本，证明此范围的跨语言磁盘格式读取和创世计算；它不是由完整Besu进程导出的现网快照，也不证明历史执行或验证节点互操作。

复现示例，依赖目录和输出目录应使用专门的新目录：

```sh
mkdir -p /tmp/qtsos-reference-deps
curl -fL https://repo.maven.apache.org/maven2/org/rocksdb/rocksdbjni/9.7.3/rocksdbjni-9.7.3.jar \
  -o /tmp/qtsos-reference-deps/rocksdbjni-9.7.3.jar
curl -fL https://repo.maven.apache.org/maven2/org/bouncycastle/bcprov-jdk18on/1.80/bcprov-jdk18on-1.80.jar \
  -o /tmp/qtsos-reference-deps/bcprov-jdk18on-1.80.jar
javac -cp '/tmp/qtsos-reference-deps/*' -d /tmp/qtsos-reference-deps \
  tools/reference/GenerateBonsaiFixture.java
java -cp '/tmp/qtsos-reference-deps:/tmp/qtsos-reference-deps/*' \
  GenerateBonsaiFixture /tmp/qtsos-reference-snapshot
cargo build -p qtsos-node --features storage-import --locked
./target/debug/qtsos besu-inspect --data /tmp/qtsos-reference-snapshot
./target/debug/qtsos besu-verify-data --data /tmp/qtsos-reference-snapshot \
  --genesis configs/chain-88868.genesis.json --bodies
```

生成器会拒绝已存在的输出目录；不要把生产data路径作为参数。独立向量中的创世哈希只是所提供配置的计算结果，仍需与现网第0块对照。
