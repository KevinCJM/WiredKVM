# 雷电性能实测

以下命令都从 `thunderbolt-mac` 目录运行。先用雷电线连接两台 Mac，在 Book 和 mini 的正常应用中完成配对。每组结果标记方向、机器型号、macOS 版本和测量日期。

## 内存到内存

在两端预先构建独立命令。

```sh
cargo build --locked --release --example tb-bench
```

Book 先运行以下命令。它显示当前雷电接口及 IPv4 地址，等待 90 秒，接受一次连接后关闭监听。

```sh
./target/release/examples/tb-bench book
```

mini 将 Book 打印的地址输入以下命令。可在任一端命令末尾加 `--interface 接口名` 来选择特定雷电接口。若设置了 `CARGO_TARGET_DIR`，可执行文件在该目录的 `release/examples` 下。

```sh
read -r BOOK_THUNDERBOLT_IPV4
./target/release/examples/tb-bench mini "$BOOK_THUNDERBOLT_IPV4"
```

两端使用应用已有的钥匙串身份和对端公钥。独立可执行文件首次读取钥匙串时，macOS 可能要求确认。TCP 47385 只绑定经校验的雷电接口，测量期间持续复核接口。拔线、对端身份变化或数据不完整会中止测量。

工具依次传送 Book → mini 和 mini → Book 各 1 GiB。每个方向由发送端计时，从首块发送到收到整段核验成功的确认。两端打印相同的 JSON 结果，包含有效载荷字节数、秒数、MiB/s 和十进制 Gbit/s。时间含应用分帧、Noise 加解密、内存比较和确认往返。

## 两端磁盘

Book 和 mini 各运行一次。三个 Python 子命令都默认使用系统临时目录，可加 `--directory 已存在的目录` 测量指定本地磁盘卷。每次创建私有空目录，结束时清理本次的 1 GiB 文件。记录顺序写、顺序读的耗时及工具打印的缓存模式，写入计时包含 `fsync`。

```sh
python3 scripts/tb_finder_bench.py disk
```

## Finder 完整复制

开启两端已经配对的应用。源机运行以下命令并保留终端，按提示在 Finder 中复制样本。

```sh
python3 scripts/tb_finder_bench.py finder-source
```

目标机运行以下命令，工具会在 Finder 打开本次的空目录。计时开始后切回 Finder，按一次 ⌘V。看到 Finder 完成时返回终端结束计时，再输入源端 SHA-256。将两台 Mac 的角色对调，重新测一次。

```sh
python3 scripts/tb_finder_bench.py finder-target
```

该耗时包含人工切换窗口的延迟，目标文件的完整 SHA-256 在计时结束后读取。保存两端摘要、字节数及目标端计时结果。若需要精确到视频帧的 Finder 界面时长，可另记录 ⌘V 到复制进度结束的画面时间。
