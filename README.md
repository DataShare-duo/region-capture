# 选区截图 · RegionCapture

Windows 11 x64 便携工具，用同一个选区复制截图、保存 PNG、录制 GIF 或置顶贴图

## 使用

1. 双击 [RegionCapture.exe](dist/RegionCapture.exe)，在系统托盘或隐藏图标区找到青色取景框图标
2. 按 `Ctrl + Alt + G` 或点击托盘图标，拖动鼠标框选。松手后会保留选区边框和尺寸，可以重新拖动选区，按 `Esc` 取消
3. 点选区旁的按钮，或使用下面的按键

| 操作 | 按键 | 结果 |
| --- | --- | --- |
| 复制 | `C` 或 `Enter` | 把截图复制到剪贴板，可直接粘贴 |
| 保存 PNG | `S` | 选择本地文件位置 |
| 录制 GIF | `G` | 收起选区界面，开始录制框内画面 |
| 贴图 | `P` | 把截图以原尺寸置顶，左键拖动，右键关闭 |

录制时会保留青色选区边框，鼠标可以穿过边框操作桌面。点击边框下方的「完成」，或按 `Ctrl + Alt + G` 停止录制，再选择 GIF 保存位置。屏幕底边空间不足时，「完成」会贴近选区底边显示

导出的 GIF 保留选区的像素尺寸，目标为 10 FPS，显示鼠标指针和点击圆环

右键托盘图标可以框选、停止录制、关闭所有贴图或退出。热键被占用时可以用托盘操作

## 从源码构建

使用 Rust 1.93 或更高版本、MSVC x64 工具链和 Windows SDK

```powershell
cargo test --locked
cargo build --locked --release --target x86_64-pc-windows-msvc
```

构建输出位于 `target/x86_64-pc-windows-msvc/release/RegionCapture.exe`，发布版可以单独复制使用
