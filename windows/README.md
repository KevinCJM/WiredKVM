# Windows 11 x64 与 macOS 有线互控

USB1 接提供键鼠的主控机，USB2 接被控机。交换主控时对调两端。跨系统版需要支持目标配置的 CH32 固件；实机验收使用 CH32V467WEU6。Windows 发布包面向 x64。

| 接线 | 主控运行 | 被控端 |
|---|---|---|
| USB1 接 Mac，USB2 接 Windows | 完整解压 Mac 主控 ZIP，打开 WiredKVM.command，首次选择 Windows | 键鼠使用 Windows 系统 HID 驱动。要用剪贴板，在 WIREDKVM 盘上打开 WIREDKVM.EXE |
| USB1 接 Windows，USB2 接 Mac | 将 Windows 主控 ZIP 完整解压到本地目录，打开 WiredKVMTray.exe | 在 WiredKVM 盘上打开「WiredKVM 临时连接」以启用剪贴板 |
| USB1 接 Mac，USB2 接 Mac | 在 Mac 主控中选择 Mac | 继续使用 Mac 程序盘和原生触点 |

目标端临时程序从只读 USB 盘直接运行。退出托盘会话后再安全推出盘。主控选择目标后会记住；改选前先结束旧会话并推出程序盘，等下一次连接生效。当前评估板换系统时，两口都拔开让板子断电，随后先接 USB1 再接 USB2。保持供电且盘仍在使用时，固件保留已有介质。

Mac 主控可在插线前打开。USB1 出现后启动连接，USB2 较晚就绪时继续等待，设备断开后重新监听。运行期间保留启动器窗口。

Windows 主控托盘可选择边缘、速度、自动返回和快捷键模式。鼠标越过选定边缘进入被控机，从相邻边缘返回；紧急返回用 Ctrl＋Alt＋Esc。macOS 主控对应 Control＋Option＋Esc。Windows 主控需要登录时自动等候设备，可从解压目录运行 Enable-ControllerAtLogin.ps1；用 -Remove 关闭。该机制只在主控机启用。

## 键鼠及剪贴板设计

- **输入。** USB1 控制器完成身份及能力握手后，按主控当前焦点路由输入。USB2 对 Windows 提供通用 HID 键盘、绝对指针、鼠标按键和滚轮。USB2 对 Mac 保留原生描述符。跨系统双指滚动使用系统滚轮事件。Mac 对 Mac 保留原生四指触点。Windows 锁屏、切换输入桌面或断线会释放远端按键，返回本机。
- **键位。** 默认把主控的复制、剪切、粘贴转换为目标系统的组合键，Mac 用 ⌘，Windows 用 Ctrl。其余按键发送物理 HID 用法，文字键位取决于目标输入法。需要按目标系统原样使用组合键时，在主控切换快捷键模式。
- **版本与传输。** 主控协调 build 16 的来源、版本、粘贴事务。macOS 观察系统粘贴板，Windows 观察 GetClipboardSequenceNumber。每台电脑的本机粘贴走原生路径；跨机粘贴固定版本并等待目标完成。文字、HTML、RTF、PNG 和文件引用按公开格式交换。图片与文件正文由独立的文件 CDC 接口通过 USB Bulk 端点传输，键鼠使用另一条队列。Windows 文件来自资源管理器，接收端通过 OLE 虚拟文件及 IStream 提供进度和按需读取。
- **Windows 多项内容。** Windows 系统剪贴板每种公开格式各存一份。多段文字按原顺序换行合并，HTML、RTF 和图片各选首份有效内容。纯文件选择使用渐进式虚拟文件；文件附带文字等内容时，先把文件流式写入临时目录并校验，再一次发布文件列表及可用的其他格式。混合文件需要额外临时磁盘空间，并受现有 180 秒粘贴事务时限约束。已发布的文件路径在当前 Windows 登录会话内保留，后续打开文件的程序可以继续读取。临时程序再次使用暂存目录时，会清理已确认结束的登录会话留下的文件。
- **粘贴目标。** 从 Mac 发起跨机粘贴时，Windows 临时程序在接收内容和执行粘贴前复核目标窗口、输入焦点及剪贴板版本。等待期间切换窗口或在 Windows 上重新复制会取消旧操作。需要再次粘贴时，在新窗口重新按一次粘贴快捷键。
- **程序盘。** Mac 主控保存两个镜像，按目标系统装载其中之一。Windows 主控包内包含 Mac 镜像及 USB 装载器。WKDUAL01 包头和内容 CRC 由装载器检查。Windows 被控端只打开目标侧的剪贴板 HID 和文件接口；输入捕获属于 USB1 主控。托盘可查看剪贴板握手状态。
- **验收。** 在两个接线方向分别验证输入、按住拖选、修饰键、双指滚动、自动返回、各自的本机粘贴，以及跨机文字、图片、多选、空文件和空目录。大文件双向比较大小与 SHA-256；传输中继续操作键鼠，并分别验证取消、睡眠及拔插恢复。Windows 实机验收和吞吐数据待取得。文件名需要在目标系统上合法；Explorer 虚拟文件路径上限为 259 个 UTF-16 代码单元。

## 离线验证与实机边界

在 macOS 上，`python3 tests/cross_os_interop.py` 将实际的 Swift 和 Rust 引擎接在隔离的剪贴板上。测试覆盖两种主控、两个方向，以及文字、带图片和备用文字的富文本、混合文件选择三类内容。另用 `python3 tests/test_wired_clipboard_capture.py` 检查快捷键与迟到粘贴；用 `cargo test --locked --manifest-path windows/clipboard/Cargo.toml` 检查文件完整性、过期事务及 Windows 格式转换。

固件模拟测试运行 `python3 experiments/mt2-petros-profile/test_live_touch.py --native-format --ram-setup --bulk-batch --bulk-profile --bulk-continuous-out --bulk-probe --cross-platform`。Windows 目标盘由 `tests/cross_os_verify_media.py` 独立解析 FAT12、提取并比对 EXE、检查 DLL 依赖。Windows 的实际设备枚举、资源管理器消费虚拟文件、系统权限、休眠重连和传输速度需要实机验收。

系统数据接口见微软的 [Shell 剪贴板格式](https://learn.microsoft.com/en-us/windows/win32/shell/clipboard)和[剪贴板序号](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-getclipboardsequencenumber)。

## 从源码构建

在具备 Visual Studio C++ 工具链、CMake 和 Rust 的 x64 Windows 开发环境中运行。MAC_IMAGE 为已校验、包含通用 macOS 线内应用的 WKDUAL01 镜像路径。

~~~powershell
rustup target add x86_64-pc-windows-msvc
cmake -S windows -B build/win -A x64 "-DWIREDKVM_MAC_ASSET=$env:MAC_IMAGE"
cmake --build build/win --config Release
cpack --config build/win/CPackConfig.cmake -C Release -B build/win
~~~

WiredKVMCompanion.exe 用于 Mac 主控的 Windows 目标程序盘。向 scripts/build_portable_host.py 提供 --windows-companion 和此 EXE 的路径会生成对应 FAT12 镜像并将其加入 Mac 运行清单。主控二进制及 Windows 盘可在 macOS 上使用 LLVM-MinGW 与 x86_64-pc-windows-gnullvm 交叉构建。


在 Windows 开发机上配置时可加 `-DWIREDKVM_WINDOWS_TESTS=ON`，构建后运行 `ctest --test-dir build/win -C Release --output-on-failure`。其中两项直接调用 Windows 键鼠回调和 Explorer COM 对象，使用隔离的合成输入。实机功能验收另按前述两种接线进行。

CH32V467 候选使用本项目现有的修补版 WCH SDK 和 RISC-V 工具链生成。从项目根目录执行下列命令，指定 SDK 目录、GCC 前缀和新的输出目录。

~~~sh
python3 experiments/mt2-petros-profile/build_profile.py --build \
  --sdk "$WCH_SDK" --gcc-prefix "$WCH_GCC_PREFIX" \
  --pointer-collections --absolute-mouse-logical --live-touch --native-format \
  --ram-setup --bulk-batch --bulk-profile --bulk-continuous-out --bulk-probe --cross-platform \
  --output experiments/mt2-petros-profile/candidate-cross-os
~~~
