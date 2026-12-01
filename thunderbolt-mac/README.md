# WiredKVM 雷电直连版

Book 提供键盘和指针，mini 使用自己的显示器。两端的已登录桌面通过雷电网桥传输输入和剪贴板。首版包兼容 macOS 13 起；内置触控板的四指动作适配当前只在 Apple Silicon 的 macOS 15.6.1 启用。

### 第一次连接

1. 用支持雷电的线直连两台 Mac 的雷电口。保持两台机器唤醒、解锁，允许 macOS 正常询问的配件连接。系统设置「网络」中的 Thunderbolt Bridge 应有可用 IPv4。只有 USB-C 外形或充电功能的线不能建立雷电网桥。
2. 解压 Book.zip，将 Thunderbolt KVM Book.app 放进应用程序文件夹并打开。在菜单栏选择「显示 mini 安装链接」。用 mini 的浏览器打开 Book 给出的地址，将 mini.pkg 安装到 mini，打开 Thunderbolt KVM mini。安装包来自 Book，连接和分发均限定到雷电接口。成功发送一次后分发入口关闭，可通过菜单重新开启。
3. 两台机器分别确认辅助功能、输入监控、本地网络和所需的登录项权限。核对屏幕上的六位配对码相同后，分别确认。若无独立键鼠，首次可用已有控制设备完成这一步。
4. Book 右边缘进入 mini，mini 左边缘回到 Book。紧急返回用 Control＋Option＋Esc。本机复制粘贴仍由所在应用处理。文件和文件夹在 Finder 用 ⌘C、⌘V，图片内容粘贴至支持图片的应用。

登录项获准后，两台 Mac 登录桌面即等待重连。锁屏、拔线或失去输入权限会结束远程输入。用户从菜单退出会暂停本次登录的应用，手动打开或下次登录可恢复。双机界面、实际权限及 OS 更新后的触点支持需在目标系统验证。

### 文件与手势

- 键鼠与大文件分别使用两条已认证加密连接，第二条绑定同一次会话。双向认证使用 Noise XX，配对身份存入各自登录钥匙串。
- 文本、HTML、RTF、图片和多个文件项按系统剪贴板处理。切换焦点、新复制和取消会废弃旧事务。大文件分块落盘后校验 SHA-256。
- 满足条件的大型普通文件使用只绑定本机回环的只读 WebDAV 给 Finder 提供渐进读取；跨机数据始终走雷电。macOS 可能要求允许访问网络卷。目录、资源叉、特殊属性和不能使用渐进入口的情形先完整接收校验，再交给 Finder。符号链接、特殊文件和无法保真的受保护属性会报告失败。
- 鼠标滚轮与触控板滚动分别处理。支持的四指动作转换为 mini 的桌面切换、调度中心和应用窗口快捷键，依赖 mini 已启用对应快捷键。手势状态以菜单显示为准。

### 构建与检查

从本目录运行。需要 Rust、Xcode 命令行工具和 Python 3。双架构构建需安装两个对应的 Rust target。

```sh
cargo test --locked --release --workspace
cargo test --locked --release -p tb-clipboard -- --ignored --test-threads=1
sh clipboard/macos/portal/tests/run.sh
ARCHS='arm64 x86_64' bash scripts/build.sh
ARCHS='arm64 x86_64' bash scripts/verify.sh dist
```

产物在 dist/，包括 Book.zip、内嵌及单独的 mini.pkg、SHA256SUMS。默认是本地实验包，应用使用 ad-hoc 签名，安装包未获 Apple 公证。对外分发的正式构建须设置 KVM_APP_SIGN_IDENTITY、KVM_INSTALLER_SIGN_IDENTITY 和 KVM_NOTARY_PROFILE，使用自己的 Developer ID 证书与公证配置。只在已授权的测试环境中使用实验包。

### 验收与测速

本机回归覆盖配对、加密传输、断线和回连、双端输入消息、剪切及文件完整性。双机验收时，在传 1 GiB 文件期间同时试键鼠、双指、四指和返回，再验证双向文件摘要、睡眠、重启、拔线以及首次配对。分别记录两台机器的磁盘速度、直连内存吞吐和 Finder 完成时间。目标是大文件正文吞吐达到同方向网络与磁盘三者较低实测值的 80%。[测速命令与记录方法](examples/benchmark.md)

本地候选已通过两端 Rust 进程的加密回环测试、WebDAV 断流/取消/重试回归，以及普通和渐进式 1 GiB 接收后的 SHA-256 复核。安装包已检查两个架构、包内签名、Book 内嵌 mini.pkg 的逐字节一致性和模拟 GUI 进程恢复。实际雷电双机带宽、Finder 界面、授权后的四指和重启后登录仍需在两台目标机器验证。
