# 安全输入暂停跨屏时如何恢复

Book 上的应用开启 macOS 安全输入时，系统会暂停向 WiredKVM 提供键盘事件，即使该应用已经退到后台。WiredKVM 会把鼠标和键盘一起留在 Book，避免指针在 mini 上时，打字却进入 Book 的密码框。[Apple 对安全输入的说明](https://developer.apple.com/library/archive/technotes/tn2150/_index.html)

## 使用

开发板已连接、Book 桌面已解锁时，尝试从主屏边缘进入 mini。如果安全输入阻止切换，Book 会显示提示，并保留当前应用的输入焦点。

1. 正在输入密码时，先完成或取消输入。
2. 若提示提供「打开 Chrome 空白页」，可点击它离开原输入框。只有确认当前用户的 Chrome 持有安全输入时才会出现此按钮。其他应用请从该应用退出受保护的输入框。
3. 把指针移回 Book 屏幕内，再推过边缘。若仍出现提示，说明安全输入仍在生效，可以回到持有它的应用检查。接线可保持原样。

## 安装与验证

在项目根目录运行 `scripts/manage_edge_recovery.sh build` 构建，运行 `scripts/manage_edge_recovery.sh install` 在 Book 启用提示，运行 `scripts/manage_edge_recovery.sh uninstall` 移除提示程序。
