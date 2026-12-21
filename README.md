# WiredKVM

同一仓库维护两个独立项目。根据实际接线选择其中一个。

| 接线 | 工程 | 首次使用 |
| --- | --- | --- |
| Book → CH32 → 被控机 | [CH32 有线键鼠与对拷线](ch32-kvm/README.md) | 使用开发板和线内程序盘。固件、PCBA 要求、Mac 与 Windows 候选在此目录。 |
| MacBook → 直连数据线 → Mac mini | [Mac 有线直连版](thunderbolt-mac/README.md) | 在 Book 打开应用，mini 从 Book 的本地地址取得安装包；两端授权并核对配对码。 |

两个项目分别构建、安装、发布。请先执行 `cd ch32-kvm` 或 `cd thunderbolt-mac`，再运行对应工程说明中的命令。Mac 直连版用于两台 Mac 的已登录桌面。

CH32 的[打样设计文件](ch32-kvm/hardware/v407-stick/README.md)、[PCBA 需求](ch32-kvm/hardware/PCBA_REQUIREMENTS.md)和 [USB 麦克风说明](ch32-kvm/docs/research/USB_MICROPHONE.md)均在 `ch32-kvm/` 下。

**已在 Book 上运行 CH32 的用户请保留旧工程路径及其中的 `build/` 和 `results/`。** 登录项可能仍从这些目录加载键鼠、触控或麦克风程序。仅切换源码无需重装。需要迁移时，请先阅读 [Book 运行时迁移说明](ch32-kvm/docs/CONTROL_RUNTIME_MIGRATION.md)。
