# Vulcan Token Router

面向个人设备的 Rust AI API 路由器。将上游账号、模型别名和费用规则集中管理，供同一台设备上的客户端使用。默认只监听 **`127.0.0.1:17864`**；不开放局域网、远程访问或 CORS。管理界面是 Rust/egui 绘制的独立桌面窗口，不依赖浏览器、WebView 或前端服务。关闭窗口不会停止后台转发。

## 快速开始

Ubuntu 可用 `sudo apt install ./vulcan-token-router_0.1.19-1_amd64.deb` 安装（以实际文件名为准），然后从应用菜单打开 **Vulcan Token Router**。使用免安装包时，解压后启动桌面程序：Linux 为 `vulcan-token-router`，Windows 双击 `vulcan-token-router.exe`，macOS 打开 `Vulcan Token Router.app`。也可从源码运行：

```bash
bash scripts/run.sh
```

脚本通过 Cargo 编译当前源码并启动桌面应用，不依赖已安装的版本。若依赖已缓存，可用 `bash scripts/run.sh --offline` 离线运行。

1. **上游供应商**：输入名称、Base URL、API Key 和上游实际支持的协议，保存后点「获取模型」。Base URL 是接口前缀，不是完整的模型或聊天地址。例如标准 OpenAI 兼容入口通常是 `https://api.example.com/v1`，有些供应商的前缀也可以不含 `/v1`。Anthropic Messages 上游如只填域名，会自动补 `/v1`；同一供应商提供 OpenAI 和 Messages 时请分两条上游录入。可从获取的模型中选择「默认模型」，也可手填上游模型 ID（包括上游未开放 `/models` 的情况）。
2. **模型路由**：获取模型后，页面会按上游自动展示可搜索、可多选的等宽模型卡片网格，列数随窗口宽度调整。勾选要接入的模型后，可从已勾选模型中指定默认模型。选择缺价的默认模型会自动查询该上游的模型目录并尝试导入报价。勾选目标客户端后，在「模型路由」点「一键应用」，或在「客户端接入」点「一键启动」；程序只会为各客户端注册协议兼容的已选模型。未勾选模型时不能应用。
3. **客户端接入**：勾选一个或多个客户端卡片，再点击「一键启动」为所选客户端开启代理接入。配置路径自动确定。检测到可以安全合并的冲突会自动备份并重新应用，不需要先关闭接入。若要撤销某个客户端此前的接入，打开该卡片的「接入状态」，点击「恢复原配置」。Vulcan 会写入本机转发地址、该客户端独立的本地 Key 和模型列表（只应用所选且兼容的模型）。重启或重载客户端后，在模型选择器中切换。
4. **计价规则**：编辑数据目录的 `pricing.json`，保存后点击「重新加载」。在**用量账本**通过日历选起止日期（含首尾），或选「今天」「最近 7 天」「本月」，再点击「筛选 / 刷新账本」。打开用量账本的「用量统计」时，每 60 秒按已应用的筛选条件自动刷新；统计仅读取本机账本，不调用模型、不消耗 Token。请求柱状图按统计时区和所选客户端聚合全部匹配记录，不受明细翻页影响；请求明细在固定高度区域内独立滚动。账本按实际模型 ID 汇总各类 Token 和费用，总费用按币种分别显示，不折算汇率。日期范围较长时，柱状图自动合并相邻天，悬停可查看日期区间与请求次数。

### 客户端与协议

| 客户端 | 接入点 | 支持的上游协议 |
|---|---|---|
| VS Code / Copilot Chat | 当前 Profile 的 `chatLanguageModels.json` 注册 Vulcan 模型，同目录 `settings.json` 写入 `chat.defaultModel`。自动检测 Stable / Insiders 的标准位置；首次自动接入不支持非标准 Profile 路径。 | Chat Completions、Responses、Messages |
| Claude Code（VS Code 扩展 / CLI） | 共用用户 `~/.claude/settings.json`（或 `CLAUDE_CONFIG_DIR`），配置默认模型、网关 `env` 及模型选择器，可用 `/model` 切换。完整列表和自定义名称需要 Claude Code 2.1.242 或更新版本。 | Anthropic Messages，含 `/messages/count_tokens` 透传 |
| Codex（VS Code 扩展 / CLI） | 共用 `~/.codex/config.toml`（或 `CODEX_HOME`），生成本地模型目录；使用支持 `model_catalog_json` 的版本，不需要设置 Key 环境变量。不会改写 Codex 登录文件。 | Responses HTTP/SSE，含 `/responses/compact` 透传（上游需支持） |
| OpenClaw | `~/.openclaw/openclaw.json` 或 `OPENCLAW_CONFIG_PATH`；添加自定义供应商并调整默认模型。适用于本机网关。 | Chat Completions、Responses、Messages |
| DeepSeek Harness | `$DSH_HOME/profiles/<profile>/cordis.patch.yml`（默认 home 为 `~/.dsh`），需要支持 `llm-pi-ai`、默认模型插件及版本 1 凭据文件的 profile。Key 写入 Harness 本地 `.credentials.yaml`。 | Chat Completions、Responses、Messages |

**Copilot Chat 排查：** 如果从未生成 `vulcan/` 开头的模型 ID，勾选「VS Code / Copilot Chat」和兼容模型，在「模型路由」选择默认模型并直接点「一键应用」。Vulcan 生成 `vulcan/<别名>` 作为 Copilot 模型 ID，避免与 CC Switch 等供应商的原模型 ID 重名，但不删除其配置。重载 VS Code 后请新建 Copilot Chat 对话，然后在用量账本筛选 VS Code 确认请求确实经过 Vulcan。旧对话可能保留原模型。若新对话未使用 Vulcan，检查当前 Profile 和工作区默认模型是否覆盖了配置，并在聊天模型选择器中确认 Vulcan 可见。需要使用支持 Custom Endpoint 与 `chat.defaultModel` 的 VS Code 版本；此接入不管理 VS Code 内的 Codex / Claude Code 扩展，也不切换 Copilot 行内补全。

**同时接入 VS Code 的 Codex 和 Claude Code 扩展：** 在「客户端接入」分别选择两个扩展。Codex 需要该客户端自己的 **Responses** 路由；Claude Code 需要自己的 **Anthropic Messages** 路由。只有 Copilot 路由时，无法接入这两个客户端。请到「上游供应商」配置兼容上游，再到「模型路由」勾选模型。仅支持 Chat Completions 的地址不能用于 Codex 或 Claude Code。首次使用扩展时先打开一次，让它建立用户配置目录。获取并选中兼容模型后，在客户端接入页勾选两个扩展并一键启动；这不会改变 Copilot Chat 的接入配置。执行 VS Code 的「Developer: Reload Window」后，在两个扩展中各开一条新会话、发一条消息，再在用量账本分别筛选 Codex 和 Claude Code。若无记录，请检查项目配置、扩展环境变量（例如 `claudeCode.environmentVariables`）或启动参数是否覆盖了用户配置。若 Claude Code 仍显示登录提示，可检查当前扩展是否提供 `Claude Code: Disable Login Prompt`。仅支持与 Vulcan 共用本机回环网络和配置文件的扩展进程；不自动接入 Remote SSH、容器或 WSL。

**Codex 报模型别名 404：** Responses 请求优先按 Codex 路由别名匹配，其次匹配唯一的已配置真实模型 ID。若只有一条 Codex Responses 路由，则旧会话中的模型名可回退到这条路由；若有多条且无法匹配，不替你选择上游。账本按实际转发的模型计价。升级后请先停止旧的 Vulcan 后台，再启动新版，否则会继续使用旧代理逻辑。

**Codex 提示「文件冲突」：** 直接点「一键应用」。当 CC Switch 等工具更改顶层模型或供应商时，Vulcan 会先保存 `client-switch-codex-recovery-*.json`，再启用自己的模型和供应商配置，同时保留外部供应商和其他无关设置，不改动 `auth.json`。如果 Vulcan 的模型目录或供应商条目被改写、其他配置仍引用它们，或 TOML 无法解析，Vulcan 会停止而不是强制覆盖。若其他工具持续改写同一个文件，请先暂停该工具，再重试。应用后重启 Codex CLI 或重载 VS Code，并新建会话。

**切换已接入的模型：** Copilot Chat 和 Codex 的 VS Code 扩展使用各自的模型选择器，Codex CLI 和 Claude Code CLI 可使用 `/model`，Claude Code 扩展可使用其模型选择器。修改模型勾选后，点击「重新启动」同步客户端模型列表。VS Code 请执行「Developer: Reload Window」并新建会话。接入时选的默认项只用于初始化，不需要重新写入接入配置就能在客户端切换已注册模型。上游必须支持相应客户端的协议；注册模型并不保证它支持客户端使用的所有能力。

**默认模型优先级：** 一键应用时优先使用「模型路由」上指定的默认模型（必须已勾选且兼容当前客户端）；否则从兼容的已选模型中优先使用「上游供应商」里设置的默认模型，再尝试保留 Codex 当前已选且仍可用的模型，最后使用首条兼容路由。路由页的默认模型随成功的一键应用方案保存，不会修改已打开的会话。

**关闭与恢复：** 建议先退出客户端再切换。开启前会在 Vulcan 数据目录保存 `client-switch-<客户端>.json`，开启过程中不改动无关配置值；JSON/JSONC/JSON5 和 YAML 写入时可能重新排版或移除注释。关闭时若配置仍与接管时一致，逐字节恢复原文件，并删除接管时新建的文件。Claude Code 只用模型选择器切换到另一条已注册路由（或恢复 Default）时，不会因此触发文件冲突。若外部修改导致冲突，关闭操作不会强制覆盖；一键应用会尝试合并可以安全保留的外部改动，并保存 `client-switch-<客户端>-recovery-*.json`。如果无法安全合并，请在「打开备份目录」中检查备份，比较 `files` 中的 `before.text`（原文，`before: null` 表示原先没有该文件）和 `after`（Vulcan 写入的内容），保留当前版本副本后再解决冲突并重试。备份可能含原客户端凭据，请勿分享、同步或提交。

修改 Vulcan 端口、模型别名、显示名或默认模型后，直接点「一键应用」即可重新生成客户端配置。客户端的项目级设置、启动参数、环境变量以及已打开的会话仍可能有更高优先级；自动接入不会修改项目文件或中断会话。
转发是**同协议**透传，不把 Chat Completions 自动翻译为 Responses 或 Messages。线上代理只开放列出的 POST 路径及 GET 模型列表；不支持 WebSocket、Responses 资源读写、上传、批处理、嵌入、音频或支付。工具调用、推理、图像输入、上下文上限等取决于模型和上游的真实能力。客户端配置中的模型容量是通用默认值，请按上游实际能力使用。DeepSeek Harness 是开发预览，较旧版本的设置项可能不同。VS Code Remote、Docker、WSL 或远端 OpenClaw 若不共享本机的 loopback，不能直接使用宿主机的 `127.0.0.1`，不建议为此把本路由暴露到网络。

## 后台、自启动和数据

- 不带参数运行：启动或复用后台进程，并打开桌面窗口。
- `--background`：只启动后台，不打开界面。`--stop`：停止后台。`--serve`：前台运行，便于调试。`--port 17865`：覆盖默认端口，同一数据目录同一时间只允许一个实例；重开或停止这个实例时请使用相同端口。
- 在 **后台设置** 打开「关闭时最小化到托盘」（macOS 默认开启，其他平台默认关闭，保存在 `desktop.json`）。托盘就绪后点窗口关闭按钮，可用托盘菜单「打开窗口」恢复，macOS 也可点击程序坞图标恢复，或选「退出桌面（保留转发）」。未就绪时关闭窗口只退出桌面，不停止后台转发。
- Linux 通过本机桌面会话 D-Bus 连接 StatusNotifierItem 托盘，只在托盘宿主就绪后注册。托盘未启动或重启时，保持桌面窗口运行即可自动重连，无需切换开关；连续失败时，重试间隔会逐步延长至最多 60 秒。若窗口在断开时已隐藏，会自动恢复。在 Ubuntu GNOME 上，若 Ubuntu AppIndicators 已安装但停用，可在「扩展」中启用，或运行 `gnome-extensions enable ubuntu-appindicators@ubuntu.com`。如果当前运行原生 Wayland，启用托盘开关后需重新打开 Vulcan，以在可用时改用 XWayland；没有 XWayland 时不隐藏窗口。
- 导航栏 **后台设置** 的「登录自启动」开关控制当前用户登录时是否启动后台并应用最近一次成功的一键启动或重新启动方案（不会打开桌面窗口）：Linux 使用 XDG Autostart，macOS 使用 `LaunchAgents`，Windows 使用当前用户注册表 `Run`。这不是系统级服务，不会在用户登录前启动。先把二进制置于固定路径，移动后需重新注册自启动路径。macOS 上从旧版本升级且已开启自启动时，也需点击「重新注册自启动路径」。无桌面会话可用 `--background`，不加载图形界面。
- `--data-dir` 打印数据目录。默认 Linux 为 `~/.local/share/vulcan-token-router`（尊重 `XDG_DATA_HOME`），macOS 为 `~/Library/Application Support/Vulcan Token Router`，Windows 为 `%LOCALAPPDATA%\VulcanTokenRouter`。`VULCAN_DATA_DIR` 可设绝对路径以隔离测试数据（此时不注册自启动；Unix 下目录须为 `0700`）。
- `settings.json`、`keys.json` 存放本机凭据，**未使用系统钥匙串或磁盘加密**。Unix 数据目录仅对当前用户开放；Windows 使用用户配置目录继承的访问控制。不要同步或分享这些文件。账本 `usage.sqlite3` 不记录提示词、响应正文或 Key；后台诊断在 `router.log`。备份或清理前先停止进程。

## 分时计价

计价规则保存在数据目录下的 **`pricing.json`** 中。首次启动会创建 `{"rules": []}`；从旧版升级时请先用 `--stop` 停止已运行的旧后台。如果尚无 `pricing.json`，新版启动时会迁移 `settings.json` 中已有的 `prices`，清除已迁移的旧字段，并保留历史用量数据库；已有的 `pricing.json` 优先，不会被旧设置覆盖。

选择路由默认模型或保存新的上游默认模型时，如果它没有当前生效的计价规则，Vulcan 会请求该上游的 `/models`，导入目录中尚未配置的完整报价。「模型路由 → 同步价格」可手动重试。支持的目录条目示例：

```json
{"id":"provider/model-id","pricing":{"unit":"per_million_tokens","currency":"USD","input":"2","output":"8","cache_read":"0.2","cache_write":"0"}}
```

同步不会覆盖已有的人工、分时或未来生效规则。若上游不提供此格式的完整报价，仍可正常转发和记录上游返回的用量，但需要手动补价：

1. 在桌面端「上游供应商」复制对应的**上游 ID**。模型字段填写上游真实模型 ID，不能填客户端别名。
2. 在「05 用量账本 → 计价规则」点「打开所在目录」，用文本编辑器修改 `pricing.json`。可以从 [pricing.example.json](examples/pricing.example.json) 或窗口中的「复制 JSON 示例」起步。
3. 保存后点「重新加载 pricing.json」，或在命令行运行 `vulcan-token-router --reload-pricing`。若 JSON 或规则无效，运行中的后台继续使用上一次成功加载的规则；如果启动时文件就无效，转发照常，但修复并加载前请求不计价。文件不会自动监视，未保存或未加载的修改不会影响请求。停用所有计价规则请明确保存 `{"rules": []}`。

四类单价分别为 `input`、`output`、`cache_read`、`cache_write`，单位是**每百万 Token**，使用至多六位小数的 JSON **字符串**。`currency` 为三字母大写代码。不预置官方价格，也不做汇率换算。`daily` 可省略表示全天，或写 `{"start":"23:00:00","end":"05:00:00","offset_minutes":480}`。`from`、`until` 可省略，填写时使用带时区的 RFC 3339 时间，例如 `2027-01-01T00:00:00+08:00`。`priority` 为整数，省略时默认 `0`。未配置的上游 ID 可保留在 JSON 中，但不会命中路由。

例如某模型可以有同优先级的「全天」和「23:00–05:00，UTC+08:00」两条规则；后者会在时段内覆盖全天规则。每日时间使用显式固定 UTC 偏移（UTC+08:00 填 `480`），支持跨午夜，不自动调整夏令时。规则也可设置仅在某日期范围内生效。所有范围均为左闭右开。命中多条规则时，依次比较 **优先级 → 是否为每日时段规则 → 最近的生效起点 → 配置中靠后的规则**。

费用按**开始请求时**选中的规则计算并写入账本，修改规则不会重算历史记录。Chat/Responses 从总输入里扣除已报告的缓存命中量；DeepSeek 兼容 `prompt_cache_hit_tokens`，Messages 使用普通输入、缓存读和缓存写的独立数值。流式调用仅根据上游返回的 `usage` 统计；Chat 上游支持时可开启 `stream_options.include_usage` 注入。没有完整用量或价格的请求不会被记作零费用。使用上游账单核对实际扣款；本机估算不包含税、套餐抵扣、工具附加费、分档上下文定价或完整的外部用量。上游没返回独立 cache write 用量的协议不会凭空推算缓存写入费用。

## 打包与测试

先安装 Rust（至少 1.91）及本机 C 编译工具链（Linux `build-essential`，macOS Xcode Command Line Tools，Windows Visual Studio Build Tools 的 C++ 工作负载及 Git Bash）。分别在目标平台执行：

```bash
bash scripts/package.sh
# 可选：同平台多架构或已配置交叉链接器/C 编译器
bash scripts/package.sh --target aarch64-apple-darwin
# 离线缓存完备时
bash scripts/package.sh --offline
# 读取自定义 .deb 元数据
bash scripts/package.sh --deb-config ./scripts/deb.control
```

产物在 `dist/`：Ubuntu 打包 GNU/Linux 目标时自动生成 `.deb`（支持 `amd64` / `arm64`，安装应用菜单入口与图标）。Linux/macOS 保留 `.tar.gz`（macOS 内为 `.app`），Windows 为 `.zip`（内为窗口程序 `.exe`）。在其他支持 `dpkg-deb` 的构建环境可以用 `--deb`，只需要压缩包可以用 `--no-deb`。

**修改 `.deb` 元数据：** 编辑 [scripts/deb.control](scripts/deb.control)。`Version: @VERSION@-1` 默认读取 Cargo 版本并附加 Debian 修订号，例如改成 `Version: 0.2.0-3` 即可独立指定安装包版本。也可调整维护者、简介和依赖；`@ARCH@` 根据 Rust 目标替换，`@GLIBC@` 根据编译后的 ELF 推导。构建需要 `dpkg-deb` 和 `readelf`（Ubuntu 的 `dpkg`、`binutils` 软件包）；要支持较旧的 Ubuntu，应在对应版本或兼容的构建环境编译。

压缩包包含程序、说明、计价示例和字体许可，不含本机凭据。Linux 桌面窗口需要可用的 X11 或 Wayland 会话、OpenGL/EGL 驱动以及 `libxkbcommon`；无桌面机器仍可通过 `--background` 或 `--serve` 运行后台。自定义目标不代表能从任意主机直接交叉构建，需要相应工具链和 SDK。`.github/workflows/package.yml` 提供 Linux、Windows、macOS 的 x86_64 / ARM64 原生构建和测试矩阵；在 macOS 上打包时会对 `.app` 做临时签名（ad hoc）；压缩包不是安装器，不包含 Developer ID 签名或 macOS 公证。

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

集成测试需要能在 loopback 绑定临时端口，只使用本地模拟 API，无需真实账号。主要参考 CC Switch 的供应商/模型映射和用量视图设计；接入字段参照各客户端官方说明或配置 schema。

### 内嵌界面字体

程序内嵌了 [Noto Sans CJK SC](https://github.com/notofonts/noto-cjk) 的改名子集 **Vulcan CJK**（覆盖 GB2312 和界面用字），按 SIL Open Font License 1.1 分发；许可见 `assets/OFL-VulcanCJK.txt`。系统无需为中文界面另外安装字体。

### 路由级推理设置

在桌面端「模型路由」的模型多选卡内设置输出长度和推理强度，在「客户端接入」勾选目标客户端后，可直接在「模型路由」点击「一键应用」，或在「客户端接入」启动或重新应用。修改卡片本身不会改写客户端。Codex 应用成功后会显示默认模型和推理强度，请新建会话验证，不要恢复旧会话。输出长度默认为 1,000,000 token；如果上游模型列表提供了更小的输出上限，则采用该上限。上游未报告输出上限时可手动调低。推理强度默认「高」，下拉菜单可选低、中、高或沿用客户端。

也可在配置的 `routes` 条目中填写两个可选字段（通过桌面端启动对应模型时会应用卡片设置）：

- `max_output_tokens`：正整数，限制总输出 token，而非只限制内部推理 token。Chat、Responses、Messages 分别发送为 `max_completion_tokens`、`max_output_tokens`、`max_tokens`。
- `reasoning_effort`：推理强度，例如 `high`。分别发送为 `reasoning_effort`、`reasoning.effort`、`output_config.effort`。具体可用值由上游模型决定；不支持时请选择「沿用客户端」或在直接编辑配置时省略该字段。

配置值覆盖客户端请求中的对应字段；未配置则原样透传。Messages 的 token 计数请求不应用这些覆盖。
