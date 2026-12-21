# MacBook 麦克风供 Mac mini 使用

适用对象为 USB1 接 Apple Silicon MacBook、USB2 接 Mac mini 的 Petros CH32V467 开发板。音频、键鼠和文件分别使用独立 USB 端点。固件向 mini 提供标准 USB Audio Class 2 输入，供系统音频驱动识别。[USB-IF 音频类 2.0 规范](https://usb.org/sites/default/files/Audio2_with_Errata_and_ECN_through_Sep_14_2026.pdf)

## 使用

1. 配套固件和 Book 运行包就绪后，点击 Book 菜单栏的「麦克风 → 启用麦克风共享…」，允许系统请求的麦克风权限。首次默认关闭。若菜单尚未出现，可在 **Book** 打开包内的「WiredKVM 麦克风.app」。
2. 在 mini 的「声音 → 输入」或 QuickTime「新建音频录制」中选取 WiredKVM 麦克风。打开输入电平表也可能开始录音。此时 Book 菜单显示「正在向 mini 共享」。优先使用 Book 在[声音输入设置](https://support.apple.com/en-sg/guide/mac-help/mchlp2567/mac)中选定的可用实体麦克风。
3. Book 菜单可暂停共享。鼠标移回 Book 不会打断录音。锁屏允许已开启的同一音频流继续，锁屏期间打开的新流要等到解锁。睡眠、拔线和暂停会清空旧音频。mini 关闭录音后，以系统实际关闭 USB 音频流的时刻为准。

### Book 插线自动恢复

已授权的 Book 可升级原先只在登录时打开一次麦克风菜单的启动项。新启动项每约 1.5 秒检查 USB1 的麦克风接口。仅在 Book 已解锁且恰好识别到一块匹配的板时处理。

- 共享开着时，重新接入或麦克风程序异常退出后自动恢复。mini 开始使用 USB 输入时才传送声音。
- 默认输入变成虚拟设备、被独占或消失时，优先沿用上次正常工作的实体麦克风，再尝试 Book 内置麦克风。共享菜单会显示切换状态，不改系统默认输入。**拔下耳机后仍可能传送环境声，需保密时请先暂停共享。**
- 录音时若采集停止约 0.6 秒，会重新打开输入，失败的外接设备约 30 秒后再试。板上收帧计数超过 1.5 秒未增加会重连音频接口。正常静音仍有音频帧，不会凭音量判断故障。
- 登录项每 250 毫秒检查一次菜单与音频线程的共同心跳。运行中心跳停滞 2.5 秒后先请求退出，至少 0.4 秒后仍无响应才强制退出并重新启动麦克风程序。执行前再次检查应用身份、USB、解锁和共享状态。初次启动尚无心跳时留出 12 秒。若 30 秒内连续两次强制退出，会暂停卡死检测 60 秒，防止反复重启。键鼠和剪贴板服务独立运行。
- 在菜单里「暂停共享」或「退出麦克风共享」会保存关闭状态。本次连接不再启动。下次登录或 USB1 重新识别时只询问一次，点「开启共享」恢复，点「稍后」或按 Esc 保持关闭。只重插 mini 一端不触发询问。
- 若系统已撤销权限，仍需在 Book 的隐私与安全性设置中允许麦克风。若 USB1 没有被系统识别，启动项无法触发。

已有 Book 登录项时，用 `python3 scripts/configure_microphone_autostart.py build/mic-recovery/book-v2/manifest.json --install` 切换到新构建的麦克风程序。将路径替换为实际构建的 `manifest.json` 或整包的 `runtime.json`。去掉 `--install` 只做自检，改成 `--rollback` 恢复上一份登录项。切换或回退时若其他版本还在运行，请先退出旧进程，再从对应应用启用共享。保留新旧运行包，勿清理登录项引用的目录。旧应用没有心跳时只支持退出重启。

## 单独构建和离线测试

需要 macOS 和 Xcode 命令行工具。请在项目根目录使用尚不存在的输出目录。

```sh
python3 tests/test_microphone_host.py -v
python3 scripts/build_microphone_app.py --output build/mic-recovery/book-v2
```

以上命令不会更新登录项，也不会刷写开发板。实际共享需要开发板已运行兼容的 USB 麦克风固件。离线测试使用 `firmware/ch32v407/microphone.c` 验证音频包和缓冲逻辑。

## 配套构建

- 生成 CH32V467 固件时，在 [跨系统固件构建命令](../../windows/README.md) 中保留 `--cross-platform` 和 `--bulk-continuous-out`，加上 `--usb-microphone`。只有实验室测试音版本才加 `--mic-test-tone`，该版本生成 1 kHz 音调，不采集人声。
- 用 `scripts/build_portable_companion.py` 构建线内应用时保留 `--progressive-portal`，再用 `scripts/build_portable_media.py` 生成只读盘。给 `scripts/build_portable_host.py` 传入 `--microphone-build build/mic-recovery/book-v2`，将已验证的麦克风应用打入 Book 运行包。每次构建使用新的输出目录，保留上一版以便回退。
