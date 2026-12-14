# POE2 繁中补丁 v0.5.9 · Steam Windows / macOS

适用于 Steam 国际版《Path of Exile 2》（App ID 2694490）。补丁借用日语入口 `ja-JP` 加载游戏自带的繁中资源。安装期间，登录页和界面语言列表里的「日本語」会变成「繁體中文」。还原后可再次使用日语界面。

**补丁包含开场动画和 6 段剧情过场的繁中字幕，共 117 条。** [如何重播开场动画](#影片字幕)

## 选择版本

从 [最新 Release](https://github.com/xxoo/poe2-zhtw/releases/latest) 下载与你的系统对应的 ZIP。需要自行编译时，再单独下载 **Source code**（ZIP 或 tar.gz）。`SHA256SUMS.txt` 列出了两个平台 ZIP 的 SHA-256 校验值。

| 系统 | 压缩包后缀 | 双击启动 |
| --- | --- | --- |
| Windows x64 | `windows-x64.zip` | `繁中补丁.cmd` |
| macOS，Apple Silicon | `macos-arm64.zip` | `繁中补丁.command` |

## 安装

1. 完全退出游戏，等 Steam 更新结束。将解压出的整个 `Poe2ZhTW` 文件夹放进游戏目录，和 `Bundles2` 并列。
2. 双击上表中的启动文件，核对补丁版本号和游戏目录。输入 `3` 可先做只读检查，输入 `1` 安装。
3. 启动游戏，在「选项」>「游戏」>「语言」中选择「繁體中文」，按游戏提示重启。要看影片字幕，请开启游戏中的「啟用字幕」。

仅解压文件不会安装补丁。工具不启动游戏，不修改游戏配置或客户端程序。

## 影片字幕

开场和过场动画都包含繁中字幕。

要重看带繁中字幕的开场动画，请先在游戏中选择「繁體中文」并开启「啟用字幕」，然后**完全退出游戏**，以免游戏退出时覆盖手动修改的设置。

| 系统 | 配置文件位置 |
| --- | --- |
| Windows | `%USERPROFILE%\Documents\My Games\Path of Exile 2\poe2_production_Config.ini`。如果「文档」已重定向到 OneDrive，请从实际的「文档」文件夹进入 `My Games\Path of Exile 2`。 |
| macOS | 在 Steam 库中右键点击《Path of Exile 2》，选择「管理」>「浏览本地文件」，打开游戏目录下的 `Preferences/poe2_production_Config.ini`。 |

1. 用纯文本编辑器打开已有的 `poe2_production_Config.ini`。
2. 在 `[LOGIN]` 段中，将 `seen_intro=true` 改为 `seen_intro=false`。
3. 确认 `[GENERAL]` 段中已设置 `enable_subtitles=true`。保存文件，从 Steam 启动游戏即可重看开场动画。

## 界面语言和聊天语言

| 选择「繁體中文」的位置 | 实际效果 |
| --- | --- |
| 登录页或界面语言列表 | 加载繁中界面，代码保留为 `ja-JP` |
| 聊天频道语言列表 | 进入日语频道，代码保留为 `ja-JP` |

两处共用显示名。补丁没有增加繁中聊天频道，也不会翻译聊天消息。如果原本使用 `chat_language=ja-JP`，保留原设置即可。需要英文频道时，请在聊天语言列表单独选择 English。选择日语作为替换目标是为了尽量减少互相干扰。因为日文频道消息较少，同时两种语言最为接近。

## 还原与游戏更新

**请先完全退出游戏。Steam 更新或验证游戏文件期间，请勿使用本工具。** 工具不检测进程或更新进度。写入前后会复核资源索引，替换文件前会再次比对原始内容。如果操作中途失败，工具会尝试回滚。

完全退出游戏，双击同一个文件，输入 `2`。工具会用已校验的备份还原 Steam 原始文件。还原后，登录页的「繁體中文」会恢复为「日本語」，可按需重新选择语言。

备份位于游戏目录的 `.poe2-zhtw-backups`，还原前请勿删除。**每个目标文件只用一个固定备份名，合计最多 9 份。** 语言表使用 `languages.bak`，登录图标使用 `icons.bak`。如果两项资源位于同一资源包，只使用 `languages.bak`。字幕备份与原文件同名，例如 `Art/Videos/Act1_Transition_JA.srt` 备份为 `.poe2-zhtw-backups/Act1_Transition_JA.srt`。安装时只备份实际存在的字幕，空文件也会原样备份。

**重新安装时，如果某份字幕已被删除，工具会清理它的同名旧备份，并重新写入繁中字幕。** 例如，删除 `Art/Videos/cinematic_video_JA.srt` 后重装，工具会删除 `.poe2-zhtw-backups/cinematic_video_JA.srt`（如有）。之后还原时，工具会移除补写的繁中字幕，已删除的原文件不会再出现。开场和 6 段过场字幕都按此规则处理。只读检查不会清理备份。

Steam 更新后重新安装时，工具只为需要打补丁的原版资源包替换同名备份。已安装的部分会保留原备份。重复安装不会把修改后的文件备份为原版。

本次还原的所有文件都通过内容和存在状态校验后，工具会自动删除本次用到的备份。还原失败或资源已是原版时，不会删除任何备份。如果清理时发现某份备份内容有变或无法删除，工具会保留该文件并提示，已完成的还原仍然有效。

Steam 更新或完整性验证可能覆盖部分资源，先用 `3` 检查，再按需安装或还原。遇到未知格式、资源包备份缺失或校验失败时，请先停止操作。可在 Steam 的「已安装文件」中验证游戏文件完整性，该操作也可能还原其他本地资源修改。

## 终端操作

在 `Poe2ZhTW` 目录执行。省略操作时只检查。若工具放在其他位置，用 `--game` 指定包含 `Bundles2/_.index.bin` 的游戏根目录。工具直接读取游戏资源，无需 Steam 安装清单。

Windows PowerShell

```powershell
.\poe2-zhtw.exe status
.\poe2-zhtw.exe apply
.\poe2-zhtw.exe restore
```

macOS 终端

```sh
./poe2-zhtw status
./poe2-zhtw apply
./poe2-zhtw restore
```

## 实现与测试

借鉴 [PoeChinese3 v2.7.5](https://github.com/aianlinb/LibGGPK3/blob/v2.7.5/Examples/PoeChinese3/Program.cs#L120-L157) 的语言交换思路。独立实现 Steam 索引查询、语言表处理和资源包写回，使用 [oozextract](https://crates.io/crates/oozextract) 解压，无需 LibGGPK3、.NET 或额外的 Oodle 动态库。处理 Steam 的 `Bundles2` 和 `Art/Videos`，不处理 `Content.ggpk`。

- 只读解析 `_.index.bin`，用 MurmurHash64A 定位资源。预检繁中界面、字体和 ClientStrings 标题。
- 在 `Data/Balance/Languages.dat` 交换编号 6 和 10 的资源名与显示名，保留编号、语言代码、别名和标志。编号 10 保留 `ja-JP` 和别名 `jp`，资源目录变为 `Traditional Chinese`。
- 在 `Art/UIImages1.txt` 交换 `jaJP` 和 `zhTW` 的普通及 4K 登录图标纹理引用。保留其他图标、字体、文件长度和资源偏移。
- 仅对修改涉及的分块使用 Oodle 原样存储块。写入前复核解压结果，按文件原子替换，出错时尝试回滚到操作前的状态。
- 资源包备份的前 32 字节是打补丁后整个资源包的 SHA-256 二进制值，其后是完整原文件。还原前先核对当前文件的 SHA-256，再反向交换并比对解压内容，最后用备份在内存中重新生成补丁文件，确认与当前文件逐字节一致。任一步不匹配都会停止写入。
- 还原字幕时，工具将当前文件与内置繁中 SRT 逐字节比对，包括 UTF-8 BOM 和 CRLF 换行。只有完全一致时才会还原或移除该文件。字幕备份是原文件的逐字节副本，不附加文件头、长度或哈希。还原时会核对现有过场字幕备份的时间轴。**请勿手动删除字幕备份。** 没有同名备份时，工具会视为安装前没有这份字幕，还原时会移除与内置版本完全一致的文件。

这是第三方资源补丁。在 macOS 上使用 Steam 资源副本验证了补装字幕、重复安装、还原和备份清理。自动化测试还覆盖原有自定义字幕、空文件、无开场字幕、外部修改、删除字幕后重装、过场字幕时间轴不符、出错回滚。Windows x64 程序已在 Wine 中运行自动化测试。未启动游戏验证影片中的字幕显示，也未在完整 Windows 游戏目录上测试。

使用 Rust 1.89 或更高版本。在对应系统上执行下列命令。每组的最后一条命令会以本机 Steam 安装为只读来源，默认在项目的上一级目录查找游戏，也可通过环境变量 `POE2_TEST_GAME` 指定游戏根目录。支持原版和带有效备份的已安装版本。测试仅写入临时目录。

Windows x64 在 PowerShell 中构建，输出为 `target/x86_64-pc-windows-msvc/release/poe2-zhtw.exe`。

```powershell
cargo build --release --locked --target x86_64-pc-windows-msvc
cargo test --release --locked --target x86_64-pc-windows-msvc
cargo test --release --locked --target x86_64-pc-windows-msvc steam_copy_roundtrip -- --ignored
```

macOS 在 Apple Silicon 上构建，输出为 `target/release/poe2-zhtw`。

```sh
cargo build --release --locked
cargo test --release --locked
cargo test --release --locked steam_copy_roundtrip -- --ignored
```

将相应程序和启动文件放在同一目录即可使用双击菜单。

## 发布新版本

更新并提交 `Cargo.toml`、`Cargo.lock` 和本文标题中的版本号，再推送形如 `v0.5.9` 的标签。标签去掉 `v` 后必须与 `Cargo.toml` 中的版本号一致。

[Release 工作流](https://github.com/xxoo/poe2-zhtw/actions/workflows/release.yml) 在 Windows x64 和 macOS ARM64 上分别测试、编译和打包，跳过依赖本地游戏资源的测试。两边都成功后才发布两个二进制 ZIP 和校验文件。GitHub 根据标签单独提供源码包。
