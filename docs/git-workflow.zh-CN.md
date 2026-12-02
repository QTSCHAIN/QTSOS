# Git 代码保存、更新与恢复

本仓库为 QTSOS 客户端代码的版本来源：

```text
https://github.com/QTSCHAIN/QTSOS.git
```

主分支为 `main`。首次代码快照保存在 `snapshot/2026-12-02` 分支；这是开发状态的恢复点，不代表生产就绪或正式发行。后续开发更新 `main` 或功能分支，保留快照分支作为恢复点。

## 在新机器恢复代码

在准备保存项目的目录执行：

```sh
git clone https://github.com/QTSCHAIN/QTSOS.git QTSOS
cd QTSOS
git status --short
```

Rust 工具链和原生依赖的准备见 [README](../README.md#requirements)。从仓库构建客户端：

```sh
cargo build -p qtsos-node --release --locked
./target/release/qtsos capabilities
```

克隆、拉取和构建不会启动节点，也不会连接区块链网络。当前开发与验收仍限定在本地测试链。

如果使用离线 Git 备份包恢复，将示例路径替换为备份包的实际位置：

```sh
git clone -b main /path/to/qtsos-client-2026-12-02.bundle QTSOS
cd QTSOS
git remote set-url origin https://github.com/QTSCHAIN/QTSOS.git
```

备份包包含生成时的提交历史和快照分支。需要保存到另一块磁盘或另一台机器，才能应对本机磁盘丢失。

## 更新已有代码

先检查工作区。存在本地修改时，先提交到自己的开发分支，再切换分支或拉取更新。

```sh
git status --short
git switch main
git pull --ff-only origin main
cargo build -p qtsos-node --release --locked
```

`--ff-only` 在历史发生分歧时停止，避免自动生成合并提交或覆盖本地工作。不要用强制推送处理分歧。

## 保存开发进度

功能开发使用独立分支，例如：

```sh
git switch -c feature/local-validation
# 修改代码并运行相应检查后，逐项添加本次修改的文件
git add crates/ README.md docs/ configs/ Cargo.toml Cargo.lock
git diff --cached --stat
git diff --cached
git commit -m "Improve local validation"
git push -u origin feature/local-validation
```

在 GitHub 创建 Pull Request，经检查后合并到 `main`。每次有意义的进度都应提交并推送；仅保存在本机的提交无法在本机丢失后从 GitHub 恢复。

## 回到指定代码快照

先保存当前修改，再取回远程分支，并从快照建立恢复分支：

```sh
git status --short
git fetch origin
git switch -c recovery/initial-client origin/snapshot/2026-12-02
cargo build -p qtsos-node --release --locked
```

也可以将快照分支替换为指定提交哈希。需要返回最新主分支时：

```sh
git switch main
git pull --ff-only origin main
```

代码版本恢复不会自动处理数据库格式变化；旧版本与当前数据库的兼容性必须先在副本上验证。

## GitHub 写入账号

公开仓库的克隆和拉取不需要写入权限。终端执行 `git push` 则需要对本仓库有写入权限的 GitHub 账号。Codex 的 GitHub 授权连接与系统 Git 保存的账号分别管理；如果推送返回 `Permission denied`，需要检查终端使用的账号，不能据此判断本地提交已经上传。

## 保存范围

仓库保存客户端源码、Cargo 锁文件、自有配置、测试夹具、验证工具、验证记录、许可证和开发文档。测试工具中的确定性测试密钥是公开开发夹具，不可用于真实资产。

`.gitignore` 排除了编译产物、`.local/` 运行目录、常见密钥及密码文件，以及尚在改造的浏览器目录、浏览器脚本和浏览器验证报告。浏览器继续保留在原本的本地目录，暂不上传。

节点数据库、验证者和用户私钥、钱包 keystore、签名器日志及独立防回滚锚点需要另外备份。Git 负责恢复代码；恢复代码时，签名器防双签记录和防回滚锚点必须保留，不能跟随旧代码回退。
