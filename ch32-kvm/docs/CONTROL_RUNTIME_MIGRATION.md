# Book 已安装的 CH32 运行时迁移

适用于已有便携版 `com.wiredkvm.control-autostart` 的 Book。源码搬到 `ch32-kvm/` 后，原有 LaunchAgent 仍可能引用旧工程 `build/` 中的捕获器和程序盘，以及 `results/` 中的触控帮助程序。准备期间请保留旧目录和运行进程。

迁移工具只处理控制服务。若另有独立的麦克风登录项，迁移控制服务后仍需保留该登录项引用的程序和目录。

在 `ch32-kvm` 目录执行。先将 `old_checkout` 设置为当前已安装配置引用的旧工程绝对路径。`stage` 是保存备份的新目录，需长期保留。

```sh
stage="$HOME/Library/Application Support/WiredKVM/ch32-runtime-migration-$(date +%Y%m%d-%H%M%S)"
python3 -B scripts/migrate_control_runtime.py audit --source-root "$old_checkout"
python3 -B scripts/migrate_control_runtime.py prepare "$stage" --source-root "$old_checkout"
```

`audit` 校验服务配置的五项 SHA-256、程序盘运行清单中的路径和哈希、安装清单，以及 LaunchAgent 的 `WK_RAW_TOUCH_HELPER`。有 Windows 程序盘时也会核对。`prepare` 将已安装的配置、LaunchAgent、监督程序、旧运行时清单和实际引用的文件备份到 `stage/backup`，生成 `stage/candidate`，输出 `planSHA256`。保存该值为 shell 变量 `plan_sha256` 后可重复检查。

```sh
python3 -B scripts/migrate_control_runtime.py verify "$stage" --plan-sha256 "$plan_sha256"
```

**安排实机切换窗口后**，接好原 CH32 并在 Book 用户桌面执行下列命令。它会把核验过的运行时复制到 `~/Library/Application Support/WiredKVM/control-autostart/runtimes/<版本>/`，保留监督程序路径，以正式捕获器路径执行一次无 USB 的 Aqua 权限预检。预检通过后，脚本重载原 LaunchAgent，使用独立的状态目录，并等待新鲜的输入就绪状态。macOS 要求重新授权时，先在系统设置中按正常流程处理，再重新切换。

```sh
python3 -B scripts/migrate_control_runtime.py activate "$stage" --plan-sha256 "$plan_sha256"
```

切换失败会尝试恢复原配置、安装清单和 LaunchAgent，再启动旧服务并核查输入就绪。发生断电或进程被强制终止时，也可用相同计划回退。脚本在遇到第三方修改或旧运行时哈希变化时停止并保留备份。回退依赖旧运行时的原路径，请在完成双机键鼠、手势、剪贴板、拔插和重新登录验收前保留整个旧目录及 `stage`。

```sh
python3 -B scripts/migrate_control_runtime.py rollback "$stage" --plan-sha256 "$plan_sha256"
```

离线回归使用临时用户目录和模拟 LaunchAgent。

```sh
python3 -B tests/test_migrate_control_runtime.py
```
