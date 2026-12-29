# TabTile

[English](README.md)

TabTile 用快捷键排布窗口，并在各个窗口之间切换，macOS 与 Windows 都能用。

## 为什么选 TabTile

- **一个程序同时管布局和切换。** 用快捷键把窗口放到位，用 ⌘Tab 或 Alt+Tab 在窗口之间切换，不用同时装两个工具。
- **macOS 与 Windows 都能用。** 两个平台共享核心的布局、切换与设置体验：Mac 版是同时支持 Apple 芯片与 Intel 的通用版本，Windows 版有原生的 x64 与 ARM64 版本。默认快捷键按各平台的习惯设置。
- **占用资源少。** 用 Rust 基于系统原生接口编写。在 macOS 与 Windows 11 ARM64 虚拟机里对发布版做的 10 分钟空闲测试中，常驻进程占用内存不到 20 MB，累计 CPU 时间不到 0.6 秒。设置界面是单独的进程，关掉窗口就退出。
- **按窗口切换，不只是按应用。** 切换器能列出其他桌面和全屏应用里的窗口。可选应用图标、窗口缩略图或标题列表三种样式，还能设多套快捷键，每套有自己的筛选条件。
- **也能切换浏览器标签页。** 在浏览器里按“当前应用”那套切换快捷键（macOS 为 ⌘\`，Windows 为 Win+\`），列出它所有窗口的标签页，可以直接切过去，或按 W 关闭；按 ←/→ 在窗口之间跳。macOS 支持 Chrome、Edge、Safari，Windows 支持 Chrome、Edge，Chrome、Edge 的垂直标签栏同样支持。每套切换快捷键都有自己的“显示浏览器标签页”开关，默认开启。
- **38 种布局动作。** 半屏、四角、三分、四分、六分、最大化、居中、放大缩小和贴边移动。半屏和四角连按同一快捷键时，尺寸在 ½、⅔、⅓ 之间循环；三分和四分则依次换位置。
- **多显示器一键送达。** 除了移到下一块、上一块，还可以给“移到第 N 块显示器”设快捷键，把当前窗口按比例搬到指定的屏。设置里的“显示器”页按实际排布画出各屏并编号（从左到右、再从上到下）；停在这一页时，每块屏的左上角会显示大号编号，方便对照。这些快捷键默认不设置。
- **Hyper Key。** 把一个不常用的键（如大写锁定）变成按住就等于按住 ⌃⌥⇧⌘（Windows 为 Ctrl+Alt+Shift+Win），快捷键里显示为 ✦。开启时可以把布局快捷键一键换成 ✦ 加原来的主键，关闭时再换回。默认关闭，详见 [Hyper Key](#hyper-key)。
- **用鼠标移动和调整窗口。** 按住修饰键移动鼠标，就能移动或调整指针下的窗口，不用点击。
- **鼠标停在哪个窗口，焦点就到哪个窗口。** 可选开启：鼠标停在某个窗口上，就把它提到最前面并获得焦点，还能设成只在移到另一块显示器时生效。默认关闭。
- **装好就能用。** 默认快捷键开箱可用，首次打开有设置引导，界面有中文与英文。
- **Windows 上不需要管理员权限。** 安装程序只为当前用户安装。
- **免费、开源、不收集数据。** Apache-2.0 许可，不收集任何使用数据；每天访问一次 GitHub 检查新版本，可在设置里关闭。

| macOS | Windows |
| --- | --- |
| ![在 macOS 上用布局快捷键和窗口切换器](docs/images/macos-demo.gif) | ![在 Windows 上用布局快捷键和窗口切换器](docs/images/windows-demo.gif) |

| macOS · 窗口切换设置 | Windows · 布局快捷键 |
| --- | --- |
| ![macOS 上的窗口切换设置，显示三种切换器样式](docs/images/macos-switcher-zh.png) | ![Windows 上的布局快捷键，显示半屏与四角布局](docs/images/windows-layout-zh.png) |

## 系统要求

| 平台 | 系统版本 | 处理器 |
| --- | --- | --- |
| macOS | macOS 14 或更高版本 | Apple 芯片、Intel |
| Windows | Windows 10 21H2 或更高版本、Windows 11 | x64、ARM64 |

## 下载与安装

从 [Releases](https://github.com/Jason213/TabTile/releases) 下载适合你设备的文件。每个版本都附有 `SHA256SUMS.txt`，可用来核对下载的文件。

| 文件 | 安装方法 |
| --- | --- |
| `TabTile-<版本>-macos-universal.dmg` | 打开磁盘映像，把 `TabTile.app` 拖到“应用程序”，再打开它。 |
| `TabTile-<版本>-windows-<x64\|arm64>-setup.exe` | 按你的处理器架构选择安装程序。它为当前用户安装到 `%LOCALAPPDATA%\Programs\TabTile`，并在开始菜单添加快捷方式。 |
| `TabTile-<版本>-windows-<x64\|arm64>.zip` | 按你的处理器架构选择压缩包，解压整个文件夹，运行其中的 `tabtile.exe`。 |

### 首次打开

- **macOS**：应用用项目自己的证书签名，没有经过 Apple 公证。如果首次打开被系统拦下，先确认文件是从 Releases 下载的，然后打开“系统设置 → 隐私与安全性”，在 TabTile 的提示旁点“仍要打开”，再按提示确认。[Apple 支持](https://support.apple.com/zh-cn/102445)
- **Windows**：安装程序和程序文件都没有代码签名。如果 Microsoft Defender SmartScreen 显示“Windows 已保护你的电脑”，先确认文件是从 Releases 下载的、并与 `SHA256SUMS.txt` 一致，然后选“更多信息 → 仍要运行”。

TabTile 运行后，从菜单栏或系统托盘打开设置。如果隐藏了图标，再次打开 TabTile 即可进入设置。

### 升级 TabTile

**使用 1.1.6 及更早版本时，需要先手动升级一次。** 请从 [Releases](https://github.com/Jason213/TabTile/releases) 下载最新的安装程序或磁盘映像。Windows 免安装 zip 版每次都需要手动升级，先退出 TabTile，解压新版本后再启动。

使用 macOS 版或 Windows 安装版时，点更新通知、菜单里的更新项，或“设置 → 关于”里的“安装更新”。在更新窗口里查看版本说明，确认下载和安装。macOS 上的 Sparkle 和 Windows 上的 WinSparkle 会在安装前验证更新包的 Ed25519 签名。更新成功后，TabTile 会自动重新打开。

跳过某个版本后，出现更新的版本才会再次提醒。想手动下载时，在“关于”页点“安装更新”旁的“查看下载页”。未显示新版本时，点“检查新版本”会打开最新发布页。应用内更新不可用时（包括用 `--config` 启动时），更新入口会直接打开下载页。

## macOS 授权

- **辅助功能**：管理窗口和启用快捷键都需要这项权限。首次打开时，按 TabTile 的设置引导前往“系统设置 → 隐私与安全性 → 辅助功能”，打开 TabTile。
- **屏幕录制**：只有缩略图样式的切换器需要。使用应用图标或标题列表样式可以不授权。可在 TabTile 的“权限”里打开对应的系统设置；系统中这项权限也可能叫“屏幕与系统录音”。TabTile 启动时 macOS 也可能请你确认屏幕访问，选“允许”才能继续显示缩略图。
- **升级之后**：如果快捷键失效或缩略图消失，在 TabTile 的“权限”里打开对应的系统设置，重新打开 TabTile 的权限开关。如果旧条目仍是打开状态，但 TabTile 仍提示缺少权限，删除旧条目，加入当前的 `TabTile.app` 并打开。

## 浏览器标签页

TabTile 通过系统辅助功能接口读取标签页（macOS 为辅助功能，Windows 为 UI Automation），不用浏览器扩展或远程调试；只看标签栏，不读网页内容，日志里不写标签标题。

垂直标签栏，以及标签多到挤在一起的横向标签栏，后台标签上没有关闭按钮。关闭这样的标签时，TabTile 先选中它，关掉之后再切回原来的当前标签；如果选中后浏览器仍不显示关闭按钮（Chrome 的横向标签栏在标签很窄时就是这样），TabTile 切回原标签并提示未能关闭。

已知限制：

- **Windows**：读取标签页会打开浏览器的原生辅助功能支持，此后 Chrome、Edge 的 `chrome://accessibility` 或 `edge://accessibility` 页会显示“Native accessibility API support”已开启。UI Automation 一碰到浏览器窗口就会打开这一项；TabTile 读取时不进入网页内容区域。
- 标签多到标签栏放不下时，浏览器只交出看得见的那部分标签：当前标签在其中时，列表里缺少看不见的标签且没有提示；不在其中时这个窗口按读不了处理并给出提示。
- 识别不了固定标签：按 W 会像其他标签一样尝试关闭；浏览器在固定标签上不显示关闭按钮时，提示未能关闭。
- macOS 上读不了其他桌面窗口的标签，标签列表里不含这些窗口。

## 应用功能键（macOS）

打开「设置 → 应用功能键」，从运行中的应用或应用文件选择目标。点击「触发键」右侧的录入框，按 F1–F12，可同时按住修饰键。支持的键盘在录入时会临时把顶行切为标准功能键。

- **标准功能键**会把原组合交给前台应用，无需按 Fn。如需改发其他组合，点击「目标键」右侧的录入框并按下组合键。
- 展开「手动设置」可选择触发键和修饰键。没有实体 F13–F20 时，可从目标列表选择并勾选修饰键。选择「自定义」可用 `+` 连接修饰键（`ctrl`、`alt`、`shift`、`cmd`）和物理键名。若提示「快捷键无效」，请修正或清除目标键后再保存。
- 按 Esc、离开页面、切换应用或等待约 15 秒会取消录入并保留原值。悬停时点击清除按钮，或聚焦后按 Delete 或 Backspace，可清除当前组合。清除触发键后需重新设置才能保存，清除目标键后恢复「标准功能键」。

录入只填入表单，点击「保存规则」才生效。选择「载入」可编辑已有规则。同一应用的同一组合再次保存会更新原规则，换一种输入组合会新增规则。默认没有规则，未选中的键保留原功能。切换应用后按新应用的规则处理，无规则时恢复原功能。

「重置表单」清空所选应用和触发键，目标键恢复为「标准功能键」，保留全部已保存规则。消息格式见[配置与 IPC 接口说明](docs/FUNCTION_KEYS.md#应用功能键接口)。

假设差异查看器用 F7 跳到下一处差异，用 ⇧F7 返回上一处，并把“在编辑器中打开”设为 F16，可以这样配置。

| 输入 | 目标框 | 效果 |
| --- | --- | --- |
| F7 | 标准功能键 | 直接使用 F7，⇧F7 也保留 Shift |
| F4 | `f16` | 打开当前文件 |
| ⇧F4 | `shift+f16` | 发送 ⇧F16 |
| F8 | `cmd+shift+right_bracket` | 发送 ⌘⇧] |

一旦为某个 F 键添加规则，其余没有单独指定的修饰组合会发送带原修饰键的标准 F 键。目标应用仍需支持对应组合。配置文件中的 `function_keys` 是由 `app`、`from` 和 `to` 组成的规则数组，例如 `[{"app":"com.example.viewer","from":"f7","to":"f7"}]`。旧配置不含这个字段时不启用该功能。Windows 保留这些规则，不应用它们。

- 需要辅助功能权限。TabTile 的 Hyper Key 使用全局映射表，开启它会暂停应用功能键。其他工具管理的独立键位可以保留，避免让多个工具同时处理同一个键。
- TabTile 只为能识别连接方式、且提供 macOS 顶行表的实体键盘添加临时映射。其他键盘仍可使用系统实际收到的标准 F 键。
- 如果规则没有生效，请切回「应用功能键」查看最近一次映射的提示。发生冲突时，TabTile 列出跳过的 F 键并保留原有映射。排除冲突后，切回目标应用即可重新尝试。
- 暂停、锁屏或正常退出时撤销临时映射。强制退出或崩溃可能使标准 F 键暂时保留。重新打开 TabTile 可按同一次系统启动的 `function-keys.recovery` 记录恢复。若恢复失败，请先退出其他改键程序并重新启动 macOS。
- 如果同一把键盘上有多条与临时映射完全相同的条目，TabTile 无法确定归属，会暂停恢复这把键盘并保留记录，以免误删其他程序的映射。
- 恢复记录损坏时，TabTile 会检查各键盘的映射。能确认没有残留时，Hyper Key 可正常启用。无法确认时，TabTile 保留记录并暂停启用 Hyper Key。

## Hyper Key

在设置的“布局快捷键”页顶部选择当 Hyper Key 的键。按住它再按其他键，等于按住 ⌃⌥⇧⌘（Windows 为 Ctrl+Alt+Shift+Win）再按这个键：TabTile 用到的组合执行对应动作，其余的交给前台应用。选大写锁定时，单独按一下可以保留原来的大写锁定功能（macOS 上包括用它切换输入法），也可以设成不执行任何操作。左右两侧的修饰键也能选；选了之后它不再当普通修饰键用，平时的组合键（如 ⌘C、大写字母）请改按另一侧的同名键。Windows 上选左 Win 后，键盘没有右 Win 键的话，开始菜单和 Win 组合键就用不了；右 Alt 是 AltGr 的键盘布局里，左 Alt 也没有可替代的键。

macOS 上 TabTile 在系统的键位映射表里把这个键改成一个功能键（“中转键”，可选 F17–F20，默认 F20），再把它识别为 Hyper Key；关闭 Hyper Key 或退出 TabTile 时恢复。其他 Hyper 工具也用功能键中转时，给两边选不同的中转键，否则双方会把对方的键也当成自己的 Hyper Key。“例外应用”里的应用（如虚拟机、远程桌面）在前台时，Hyper Key 让出，这个键照常可用。

已知限制：

- macOS 上焦点在密码框等安全输入框里时，Hyper Key 不起作用。
- 两个软件把同一个键当 Hyper Key 时，只有一个生效。
- Windows 上以管理员身份运行的窗口在前台时，Hyper Key 不起作用，这个键按原样工作。
- TabTile 在 macOS 上异常退出后，这个键保持改写状态，直到再次启动 TabTile。
- Windows 系统占用了一部分四修饰键组合，TabTile 没有用到的 ✦W、✦X 等组合可能经由这些系统快捷键打开应用。
- 还没松开 Hyper Key 就按下的键会当成 ✦ 组合。

## 卸载与本地数据

| 安装方式 | 卸载方法 |
| --- | --- |
| macOS | 退出 TabTile，从“应用程序”中删除 `TabTile.app`。 |
| Windows 安装程序 | 在“设置 → 应用”中卸载 TabTile，或运行安装目录里的卸载程序。 |
| Windows 免安装版 | 如果开启了开机启动，先在 TabTile 设置里关闭。退出 TabTile，删除解压出的文件夹。 |

卸载会保留以下位置的 `config.json` 与 `logs/` 目录，重新安装后可以继续使用原来的配置。

| 平台 | 配置目录 |
| --- | --- |
| macOS | `~/Library/Application Support/TabTile` |
| Windows | `%APPDATA%\TabTile` |

## 从源码构建

使用 Rust **1.100.0**。macOS 需要安装 Xcode 命令行工具；Windows 需要安装带 C++ 工具与 Windows SDK 的 Visual Studio Build Tools。在源码目录运行以下命令。

```sh
cargo build --workspace --locked
cargo test --workspace --locked
```

- **macOS**：先运行 `scripts/mac-selfsign-setup.sh` 建立本机签名身份，再运行 `scripts/mac-app-bundle.sh` 生成 `target/TabTile.app`。建立签名身份时需要在钥匙串里确认。之后一直用同一个身份，每次重新构建后 macOS 都会保留辅助功能授权。
- **Windows**：在 PowerShell 中运行 `.\target\debug\tabtile.exe`，设置程序在同一目录。要打安装程序和免安装 zip，先安装 [Inno Setup](https://jrsoftware.org/isinfo.php) 7、Python 和 [cargo-about](https://github.com/EmbarkStudios/cargo-about) 0.9.3。解压 [WinSparkle 0.9.4](https://github.com/vslavik/winsparkle/releases/tag/v0.9.4)，在对应架构的机器上运行 `packaging\windows\release.ps1 -Arch <x64|arm64> -AppName TabTile -AppId <应用标识> -Version <版本> -Iscc <ISCC.exe 路径> -OutDir target\dist -WinSparkle <WinSparkle-0.9.4 目录>`。应用标识与版本见 `scripts/app.env` 与 `Cargo.toml`。

在 macOS 上打通用磁盘映像前，先用 `rustup target add x86_64-apple-darwin aarch64-apple-darwin` 添加两个 Rust 目标，安装 Python 3 与 cargo-about 0.9.3，并按上文建好签名身份。解压 [Sparkle 2.11.1](https://github.com/sparkle-project/Sparkle/releases/tag/2.11.1)，运行 `SPARKLE_DIR="/解压目录" scripts/mac-release.sh`。该目录须包含 `Sparkle.framework` 和 `LICENSE`。要运行集成测试，先用 `scripts/mac-itest-bundle.sh` 打包 `tabtile-itest`，再运行 `scripts/mac-run.sh <子命令>`。

推送版本标签时，由 `.github/workflows/release.yml` 里的 GitHub Actions 工作流构建发布产物，发布步骤见 [docs/RELEASING.md](docs/RELEASING.md)。

## 隐私

TabTile 不收集或上传使用数据，配置和日志保存在本机。自动检查会向 GitHub 查询最新正式版，成功后每天一次，失败时约每小时重试一次。请求带有应用版本号。你可以在“设置 → 关于”关闭自动检查和更新提醒。

你打开应用内更新窗口时，Sparkle 或 WinSparkle 会从 GitHub 获取更新清单，确认后才下载更新包。这些请求带有应用版本号和更新库版本号，Windows 还会带平台标识。可选的系统信息上报保持关闭。和其他网络连接一样，服务器能看到你的 IP 地址。

## 致谢与第三方许可

感谢 [Slint](https://slint.dev/) 提供设置界面框架。改编自 MIT 许可开源项目的源码声明，以及 Slint 的许可条件，见 [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md)。

macOS 磁盘映像、Windows 安装程序和免安装 zip 都附有 `THIRD-PARTY-LICENSES`，其中列出所有随附依赖的许可和源码声明。

## 许可证

TabTile 以 [Apache License 2.0](LICENSE) 发布。再分发 TabTile 或其修改版时，请保留版权与许可声明，并随附 [NOTICE](NOTICE) 文件。
