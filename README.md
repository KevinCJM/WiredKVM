# WiredKVM

同一仓库维护两个独立项目。根据实际接线选择其中一个。

| 接线 | 工程 | 首次使用 |
| --- | --- | --- |
| Book → CH32 → 被控机 | [CH32 有线键鼠与对拷线](ch32-kvm/README.md) | 使用开发板和线内程序盘。固件、PCBA 要求、Mac 与 Windows 候选在此目录。 |
| MacBook → 直连数据线 → Mac mini | [Mac 有线直连版](thunderbolt-mac/README.md) | 在 Book 打开应用，mini 从 Book 的本地地址取得安装包；两端授权并核对配对码。 |

两个项目分别构建、安装、发布。Mac 直连版用于两台 Mac 的已登录桌面。每个版本的实测范围、测试命令和使用限制见对应工程说明。
