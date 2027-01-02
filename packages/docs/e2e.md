# 运行端到端测试

端到端验收分两层。`scripts/verify-node.py` 用真实 Node 进程验证 Bot、工单、同步和网络，不打开界面。网页和手机界面按本文的清单人工验收，只在用户明确要求时进行，CI 不执行界面验收。

`tests/e2e` 中的网页和 iOS 自动化用例写于改用 Bot 与工单之前，依赖已经移除的界面，不能作为当前产品的验收依据。仓库目前没有覆盖现有 Bot 和工单界面的自动化用例，也没有 Android 配置。

## 验证 Bot 与工单进程

使用同一提交构建的 CLI 和 Core。`--core-binary` 默认取 `vibeface` 同目录下的 `vibeface-core`。

```sh
cargo build -p vibeface -p vibeface-core --locked
python3 scripts/verify-node.py --memory-sync \
  --binary "$PWD/target/debug/vibeface" \
  --core-binary "$PWD/target/debug/vibeface-core" \
  --artifacts .artifacts/memory-sync
```

| 模式 | 覆盖内容 |
| --- | --- |
| 默认 | 数据表结构、设置不泄露密钥、工单执行、同一 `call_ref` 幂等、日志脱敏、签名日志连续、HTTP MCP 和吊销令牌 |
| `--memory-sync` | 两台 Node 入网，Bot 记忆与对话同步，草稿确认后远端执行，重启不重放，对话命令、多步计划和自动派发 |
| `--chat-agent` | 临时对话不落盘，取消运行中的工单 |
| `--phase5` | 本机工单执行，重启后的状态和签名日志 |
| `--mesh` | 私有网络发现、引导节点持久化和显式入网 |
| `--public-node` | 公共转发入口，网关与私有中继各自准入 |

`--phase1`、`--phase4`、`--auto-route` 和 `--conversation-history` 目前执行与默认模式相同的检查。`--conversation-history` 不验证对话分页。

每次运行在 `--artifacts` 下新建私有目录，使用临时身份、空闲端口和受控代理，不调用真实模型。结果写入该目录的 `report.json`。各模式串行运行，避免端口竞争。CLI 客户端和安装组网的专项见[本地按改动补充验收](ci.md#本地按改动补充验收)。进程验收通过不代表界面可用。

## 准备界面验收环境

1. 确认工作区干净，记录 `git rev-parse HEAD`。CLI、Core、网页和手机包都从这一提交构建，构建步骤见[源码构建](releasing.md#源码构建)。
2. 在已忽略的 `.artifacts/` 下新建权限为 `0700` 的目录。按[自动安装与组网](agent-setup.md)初始化两台 Node，各用独立的 `--data-dir`、`--listen` 和 `--local-listen`，用 `--root` 指定测试项目目录。启动后新建个人网络，让第二台 Node 加入。下文的 `$VF`、`$DATA` 和 `${manager[@]}` 沿用该文的写法。不要连接已有 Node 或读取真实设备目录。
3. 用隔离的 `HOME` 和 `PATH` 启动 Node，避免探测到本机的个人代理和凭证。`PATH` 中保留夹具需要的 `python3`。
4. 把受控夹具配置为两台 Node 的 `codex` 代理。夹具一次接入一个，通过本机维护接口切换：

```sh
FIXTURE="$(PYTHONPATH=scripts python3 -c 'import sys; from pathlib import Path; import verify_bots; print(verify_bots.bot_fixture(Path(sys.argv[1])))' "$RUN_DIR")"
"$VF" call --data-dir "$DATA" rpc \
  "{\"method\":\"configure_provider\",\"provider\":\"codex\",\"execution\":true,\"bin\":\"$FIXTURE\",\"env\":{}}"
```

| 夹具 | 用法 | 执行记录 |
| --- | --- | --- |
| `bot_fixture` | Bot 的长期记忆、职责和项目背景分别填 `blue-harbor`、`technical reviewer`、`project-alpine`，缺少任一项时夹具报错。`ask-for-work` 生成草稿，`ask-for-result` 追问结果 | `executions` |
| `bot_work_fixture` | `work-model-only` 生成单张草稿，`work-plan-ok` 生成两步计划，`work-plan-fail` 的第一步失败，`work-automate-plan` 用于自动派发，`work-cancel-sleep` 生成保持运行的工单 | `work-executions` |

`$RUN_DIR` 用绝对路径，项目目录不要放在 `$RUN_DIR/workspace`。执行记录写在 `$RUN_DIR` 下，用它核对执行次数和顺序。`work-cancel-sleep` 默认等待 30 秒，手动验收取消时可在临时副本里延长。

邀请、短码和口令只放在权限为 `0600` 的文件里。用 `"${manager[@]}" invite --secret-output "$INVITE"` 生成邀请，被测端提交申请后执行 `requests` 和 `confirm-join "$JOIN_ID"`。把界面上的 6 位安全码写入私有文件，再用 `approve "$JOIN_ID" --code-file "$CODE"` 批准。需要在被测端改节点设置或审批入网时加 `--manage`。

## 验收网页

启动 Node 时用 `VIBEFACE_APP_DIR` 指向同一提交的 `apps/app/dist/client`，在全新的浏览器配置中打开 `http://localhost:<端口>`，按[添加浏览器或手机](onboarding.md#添加浏览器或手机)用邀请加入。验收建网流程时另起一台未建网的 Node。然后执行[验收清单](#验收清单)中适用于网页的项目。网页的入口是 **Bot 对话**、**工单** 和 **设备与节点**，起草时切换到 **生成工单草稿**。窄屏网页通过不能代替手机验收。

## 验收清单

网页、iOS 和 Android 共用下表。每项都要在界面上操作，并用 [CLI](cli.md) 或另一台 Node 回读结果。未执行的项目标为未验证。

| 范围 | 检查 |
| --- | --- |
| 入网 | 无效链接被拒绝。有效邀请经管理端确认后显示安全码，批准后进入，重启客户端后自动重连 |
| 设备 | 设备列表显示两台 Node。保存根目录、启停和探测代理后，CLI 回读一致。无效代理有错误提示。管理端能批准和拒绝新设备。另用一台没有管理权限的客户端确认不能改节点设置 |
| Bot | 创建 Bot 并预设代理、节点和目录，编辑设置。发送消息收到回复。另一端的改名和新消息同步过来，且不重复 |
| 草稿 | 确认前没有执行记录。确认后在目标节点只执行一次，忽略的草稿不执行。结果回到原对话，追问时能引用 |
| 工单 | 新建独立工单，拉取日志，取消运行中的工单，查看失败原因。重新派发生成新工单，原记录保留。根目录外的路径被拒绝 |
| 中断 | 执行节点正常停止或被强杀后重启，工单进入终态且不重跑。检查原执行进程是否已退出 |
| 多步计划 | 先为 Bot 绑定项目和代理。卡片显示步骤编号，在提出计划的节点上点 **确认执行计划** 或发送同名命令后按依赖顺序执行。前一步失败时后续步骤不执行 |
| [对话命令](chat-tasks.md#用聊天处理工单) | 只有一个匹配对象时，“确认派发”“修改草稿，…”“取消草稿”“取消工单”生效。有多张待确认草稿时，“确认派发”不执行 |
| 自动派发（手机） | 默认需要确认。授权后从工单模式提交的计划直接执行，普通聊天仍需确认。离开对话、断线或修改 Bot 设置后授权失效 |
| 断线重连 | 客户端断开后恢复并补齐消息。全部节点恢复后自动重连。最后核对各节点上的对话和工单记录一致 |

## 编写自动化用例

只有用户明确要求时才编写或运行自动化 e2e。需要 Node.js 24.8+，或 22.22.3+，以及 pnpm 11.9.0。

```sh
pnpm install --frozen-lockfile --filter .
pnpm test:e2e:check
```

网页配置是 `tests/e2e/e2e.config.ts`，iOS 配置是 `tests/e2e/e2e.native.config.ts` 和 `tests/e2e/e2e.workspace.native.config.ts`。先把用例和夹具改到当前界面，再按文件运行：

```sh
VIBEFACE_E2E_BINARY=/absolute/path/to/vibeface \
VIBEFACE_E2E_APP_DIR=/absolute/path/to/apps/app/dist/client \
pnpm exec e2e run --config tests/e2e/e2e.config.ts <用例文件>
```

Chromium 默认下载到 `tests/e2e/.artifacts/browsers/`。保持 `workers: 1` 和 `retries: 0`，避免重复执行有副作用的操作。每项测试使用独立 Node，结束后只停止自己的进程。runner 输出位于 `tests/e2e/.artifacts/`。排查失败时读取终端指向的 `trace.md`。

## 使用 Device Hub 验收本机 Apple 设备

Device Hub 是 Xcode 自带的 Apple 设备管理应用，位于 Xcode 应用包的 `Contents/Applications/DeviceHub.app`。它用于查看和管理本机的真机与模拟器。simslim 用于精简模拟器后台服务，不负责判断产品验收是否通过。

1. 在 Device Hub 中确认目标是真机还是模拟器，并记录型号、系统版本与 UDID。可用 `xcrun devicectl list devices` 交叉核对。设备名称可能重复，安装和操作必须绑定 UDID。
2. 模拟器验收使用当前任务独立创建的设备，不要使用日常设备或其他任务的模拟器。
3. 真机验收使用明确指定的设备，并先检查配对、开发者模式和签名条件。真机需要签名有效的 `iphoneos` 构建，Simulator `.app` 不能安装到 iPhone。覆盖安装时保留原有身份和数据，不卸载、重置或清除钥匙串。
4. 安装后实际启动 App，按本次改动验证界面和操作。在任务 planning 的证据目录记录源码提交、构建来源、目标设备和验收结果。设备可用、安装成功和 App 启动成功不能代替功能验收通过。

本地 iPhone 真机和专属模拟器分别记录验收结果。Device Hub 不上传 TestFlight、不发布 App Store，也不替代签名或发布流程。

## 验收 iOS

先核对 Apple 官方最新稳定、与本次 Xcode、SDK 和设备类型兼容的 runtime，缺少时先安装。用该 runtime 新建专属模拟器并启动，记录版本、build、设备名称和 UDID。

先运行 `pnpm install --frozen-lockfile`，再在任务 worktree 根目录构建模拟器 `.app`，产物只放进 `.artifacts/native/`：

```sh
scripts/build-mobile-secure.sh ios
(cd apps/mobile && npx expo prebuild --platform ios && \
  xcodebuild -workspace ios/Vibeface.xcworkspace -scheme Vibeface -configuration Release \
    -sdk iphonesimulator -destination 'generic/platform=iOS Simulator' ARCHS=arm64 \
    -derivedDataPath ../../.artifacts/native/ios-build \
    CODE_SIGN_IDENTITY=- CODE_SIGN_STYLE=Manual DEVELOPMENT_TEAM= build)
cp -R .artifacts/native/ios-build/Build/Products/Release-iphonesimulator/Vibeface.app .artifacts/native/
xcrun simctl install "$TASK_SIMULATOR_UUID" .artifacts/native/Vibeface.app
```

必须带 `CODE_SIGN_IDENTITY=-`：ad-hoc 签名会把模拟器 entitlements 写进二进制，缺少它们时钥匙串会拒绝 SecureStore。Expo prebuild 改动了受版本控制的文件时先查明原因，不能把这类产物记为当前提交。

在加入页粘贴邀请，或用 `xcrun simctl openurl "$TASK_SIMULATOR_UUID" "$LINK"` 打开 `vibeface://join/` 链接。连接状态显示“局域网直连”或“经转发”，按实际路径记录，见[手机 App 局域网直连](node.md#手机-app-局域网直连)。结束后关闭并删除本任务的模拟器。

## 验收 Android

准备 JDK 17、Android SDK、与 App 的 `ndkVersion` 一致的 NDK（设置 `ANDROID_NDK_HOME`）、`cargo-ndk`，以及 `aarch64-linux-android` 和 `x86_64-linux-android` 两个 Rust target。

```sh
pnpm install --frozen-lockfile
scripts/build-mobile-secure.sh android
(cd apps/mobile && npx expo prebuild --platform android --no-install && \
  cd android && ./gradlew assembleRelease -PreactNativeArchitectures=arm64-v8a)
mkdir -p .artifacts/native
cp apps/mobile/android/app/build/outputs/apk/release/app-release.apk .artifacts/native/vibeface.apk
```

x86_64 模拟器把架构换成 `x86_64`。这个包沿用 Expo 模板的调试签名，只用于验收。

用 `avdmanager` 新建本任务专用的 AVD，记录型号、API 级别、系统镜像和 ABI。启动后所有命令都用 `-s` 绑定该设备的序列号：

```sh
emulator -avd "$TASK_AVD" -no-snapshot -port 5580 &
SERIAL=emulator-5580
adb -s "$SERIAL" wait-for-device
adb -s "$SERIAL" install .artifacts/native/vibeface.apk
adb -s "$SERIAL" shell monkey -p one.leaper.vibeface -c android.intent.category.LAUNCHER 1
```

Android 模拟器里的 `127.0.0.1` 指向模拟器自身，连不到宿主机的回环地址。验证经网关转发时，Node 初始化不加 `--no-mesh`，保留默认的公共发现和官方网关，确认 Node 日志出现 `gateway.attached`，App 连接状态显示“经转发”。宿主机防火墙拦截 Node 之间的直连时，可在启动前执行 `"$VF" config --data-dir "$DATA" set network.bind 127.0.0.1:<端口>`，并在记录中注明局域网直连未覆盖。

在加入页粘贴邀请。检查深链接时，用 `adb -s "$SERIAL" shell am start -a android.intent.action.VIEW -d "$LINK" one.leaper.vibeface` 打开。界面可用 `uiautomator` 或 `agent-device` 读取。除通用清单外，另查以下几项：

- 用系统自带软键盘输入，确认输入框和发送按钮没有被遮住。`adb shell input text` 和测试输入法不能代替这一项。
- 用 `adb shell am force-stop one.leaper.vibeface` 后重新打开，检查冷启动重连。
- 用 `adb shell cmd connectivity airplane-mode enable` 和 `disable` 模拟断网与恢复。
- 系统返回键逐级退出。Bot 设置有未保存的修改时，返回会先询问是否放弃。
- 从其他应用分享一段文字给 Vibeface，确认能选到已有的 Bot。可用 `adb -s "$SERIAL" shell am start -a android.intent.action.SEND -t text/plain --es android.intent.extra.TEXT hello -p one.leaper.vibeface` 触发。

真机验收使用明确指定的设备。签名不同的包无法覆盖安装，不要为了安装而卸载日常使用的 App。结束后用 `adb -s "$SERIAL" emu kill` 关闭模拟器，再用 `avdmanager delete avd -n "$TASK_AVD"` 删除。

## 手机端补充检查

iOS 和 Android 都从 **消息** 进入对话，在 **设置** 中打开工单和设备。起草时点输入框左侧的 **＋**，选 **生成工单草稿**。除通用清单外还要检查：

- 切到后台再回来，期间的新消息已补齐。当前连接的节点下线后，App 切到另一台节点。
- 长对话中停在最新消息时没有跳到最新的按钮。上滑阅读后出现按钮，新消息不打断阅读位置并显示未读数，点按钮回到最新。
- 长按消息可以复制、引用和置顶，从置顶跳到原文后能返回原位置。
- 连接状态能打开连接路径。
- 在线时打开另一网络的邀请，确认 **换网络** 后能加入新网络。**断开当前网络** 放在最后检查，记录断开后能否重新接入。
- [手机 API](user-guide.md#在手机上切换回复方式) 回复使用受控的 HTTPS 端点。节点离线时完成的问答在重连后同步，节点不重新推理，也不产生工单。

`.github/workflows/verify-mobile-ui.yml` 只检查 Arc 并构建 Android 包和 iOS 设备归档，不运行界面验收，也不生成模拟器 App。构建成功不能代替界面结果。

## 记录与清理

按平台分别记录源码提交、构建方式、设备与系统版本、实际连接路径、所用夹具和每项结果。模拟器结果不代表真机，一个平台的结果不代表另一个平台，受控夹具的结果不代表真实模型。

邀请、口令、恢复文件、Node 数据、原始日志和驱动状态都是私有材料，不要整体上传 `.artifacts/`。分享截图和录屏前确认其中没有邀请链接或凭证。结束后停止本任务启动的 Node 和驱动进程，删除临时数据目录。

## 让编码代理使用 e2e

项目已配置 Codex、Claude Code 和 Cursor 的 e2e MCP。安装依赖后重新打开可信项目会话。编写或运行测试前，读取 [e2e skill](../../.agents/skills/e2e/SKILL.md)。

当前未选择 AI 模型。需要 `agent.act` 时，先选择订阅、API 或本地模型，再按 `pnpm exec e2e guide setup` 配置 provider。ChatGPT 订阅的登录命令为 `pnpm exec e2e login openai`，完成登录后再运行模型测试。不要把凭证写入仓库；CI 保持不调用真实模型。

## 验证原生桌面窗口

Desktop 使用 GPUI。网页和手机的验收结果不能代替 Desktop 验收。

```sh
cargo test -p vibeface-desktop --features native-ui-tests --locked
VIBEFACE_E2E_DESKTOP_APP=<absolute-packaged-executable-or-mac-app> \
VIBEFACE_E2E_DESKTOP_RUNTIME=<absolute-sealed-runtime-directory> \
pnpm exec e2e run --config tests/e2e/e2e.native-desktop.config.ts
```

Linux 在有图形驱动的 X11/Wayland 会话运行；无图形会话时可用 Xvfb 和 Mesa Vulkan。该配置使用现有 e2e runner 的 tools-only 原生目标，不设置浏览器引擎或 AI 模型；workers 为 1，retries 为 0。测试调用确定性的 OS 窗口驱动，只启动自己持有的程序，使用独立 profile 和受控夹具参数，按 PID 定位 OS 窗口，发送原生键盘输入与 Enter、保存窗口 PNG，并核对 GPUI 输入/焦点/动作回执、无自动 Node、进程树和正常退出。业务、网络未知结果、本机服务、IME、焦点和无障碍仍按 [GPUI 验收矩阵](design/gpui-desktop.md#功能与验收) 分别记录。不得以窗口回执代替完整功能验证。

## 验证公益传输进程和网络边界

先构建仅用于受控 loopback 验收的 QUIC/Noise probe。构建产物必须留在任务 worktree 的 `.artifacts/`。

```sh
VIBEFACE_PROBE_SOURCE_ROOT="$PWD" \
CARGO_TARGET_DIR="$PWD/.artifacts/delivery-probe/target" \
cargo build --manifest-path tests/fixtures/delivery-probe/Cargo.toml --locked

python3 scripts/verify-node.py --delivery-charity \
  --binary /absolute/path/to/vibeface \
  --core-binary /absolute/path/to/vibeface-core \
  --artifacts .artifacts/delivery \
  --delivery-probe .artifacts/delivery-probe/target/debug/vibeface-delivery-probe
```

该模式运行四个全新 Node，验证免费全网记录（另列一台不可达的 bootstrap 节点）、默认关闭、两窗公益传输、同 intent 幂等、明确接收同意和原文件恢复。probe 使用真实产品全网记录代码和受控身份，正例必须成功到达指定 PeerID 的服务，外部 Node 必须在真实私网权限检查处遭到拒绝。验收先上传 8192 字节真实密文，再强制停止公共节点，重启后检查持久前缀和旧 offset 拒绝，最后由产品继续完成订单。摘要保存在输出路径的 `summary.json`。

构建与执行目录不同时，分别传入 `--crypto-module`、`--delivery-profile` 和 `--delivery-source-root` 的绝对路径。运行时会核对 probe 内嵌全网记录代码（`apps/core/src/net/mesh/record.rs`）的 SHA-256，拒绝使用其他源码的旧 probe。

## 验证受保护付费交付

当前 Node 只提供 Recoverable 预算付款。旧 `verify-node.py --delivery`、Strict/十三证明 runner、Android/UI 启动参数和旧 JSONL mutation 控制器已删除；不能用其旧命令或旧截图当作当前产品验收。默认公益进程验收沿用上节，不产生链或钱包副作用。

受保护真实场景使用正常当前时钟、固定产品 profile、Linux cgroup v2 和真正的 S/P/R 进程。R 先注册新的 genuine KeyBinding；S 开一个精确预付预算，分别 prepare 两笔新的 paid/recoverable 单窗口订单，再经管理成员 `confirm_batch` 明确授权同批。后台按原证明锁产生两个 genuine Source，一笔 reserveBatch 分配到不同订单 slot。R 经 `accept_batch` 明确同批接收并串行产生两个 genuine Hold；P 的正式预算状态 `ready_windows` 同时出现两窗后，操作者用 `wallet budget flush` 明确同批核验/揭钥。正常恢复不再自动要求 Open。

最小样本为每单 delivery=5、reservation=bonus=0、预算10：一份 KeyBinding 加两份 Source、两份 Hold，共五份不同真实证明。必须核对真实 reserve/hold/reveal 三种方法各自含2slot、逐单 earned5、预算 withdrawn10，以及固定 P 钱包实际净增10。S 在传输必要对象后停止，不提供任何事后签名；R 读取并校验原文件、名称、字节和 SHA-256。样本不能把旧17证明改成5，也不能把一份证明充作第二个订单。

公开 schema2 bundle 只包含已披露 capsule、公开证明、交易哈希和固定条款。官方 host 对每份 binary receipt 独立验真并拒绝错 journal；`observe-settlement.mjs` 只读同一原链的真实 runtime、canonical 条款/预算/窗口、逐窗 Source/Hold、批次 calldata、事件、余额与 gas。固定源码、CLI/Core 制品摘要、真实进程重启、钱包 lock/off 门禁、披露恢复故障和实际渲染分别留证，任何一层未执行均标未验证。

本轮 proof 构建和新genuine驱动不得放宽原7200秒证明硬界、现有 deadline、11GiB/zero-swap/64PIDs、image/profile 或时钟。需要界面验收时按本文件 e2e 规则执行最小真实表面；源码、类型检查、HTTP200 或合约测试都不代替浏览器/设备证据。操作和安全模型见 [受保护预算](paid-delivery.md)；链上观察格式见 `contracts/delivery/README.md`。

以下是本机正式入口，Actions 不提供受保护交付实验 job。先运行纯自检，再提供当前 clean HEAD 的 Linux package 下载目录或已解包目录：

```sh
python3 scripts/run-delivery-live.py --protected-selfcheck

python3 scripts/run-delivery-live.py \
  --protected-package "$PWD/.artifacts/exact-head-linux-package" \
  --source-commit "$(git rev-parse HEAD)"
```

该入口复用 `check-delivery.py` 的 canonical sandbox 构建配方，固定 Linux amd64、11GiB、zero swap、64 PIDs 和两个 Tokio workers。源码与任务缓存仍在本 worktree 的 `.artifacts/`；linked worktree 的 common Git metadata 和 `.git` 只读挂载，显式设置 `GIT_DIR`、`GIT_WORK_TREE` 和 `GIT_OPTIONAL_LOCKS=0`，始终核对 clean exact HEAD。容器以宿主 UID/GID 运行，配置在容器内以 `0600` 创建；不会改变既有缓存权限或复制工具链。

canonical 入口监督 native 与 tracked restart observer 两个同级子进程，observer 不属于 native 的后代清理树。native 只先创建 fresh native/public，再在原 start 的任何进程前等待匿名 ready FD；observer 安装同一 inotify FD 的 host inode/目录 watch，并实际完成 official info exit0、ELF 匹配及同 inode open 正控后才放行。原120秒准备门不进入 KeyBinding 或订单期限。observer 失败会阻止或中断本任务 native，原 native 中断状态如实保留。

独立 E1 窗口始终是原 `settlement-observation.json` 到 cleanup 后 `native-result.json`。要求同 inode host opens=0、无 inotify 队列/身份缺口、累计 RPC ready→stopped、前后 raw 广播数均至少7且所有写方法增量0，以及窗口内至少两份已完成的锚定账户样本相等、nonce 已结清。只容忍精确 stats 文件的预窗口 ENOENT 且不推进 baseline，终态缺失或坏数据仍失败。native 被 reap 后关闭 done FD，observer 先排空原事件队列，再对缺窗作 INCONCLUSIVE 判定。PID1 等 observer 保存并真实退出后才结束，不延长业务窗口或 key gate 凑样本。

本机入口按原生驱动既有阶段和业务期限等待，不再套用旧 Strict/UI 的 20700 秒整轮截止。KeyBinding 观察上限仍为 7400 秒，Source、Hold 各为 16000 秒；每次证明的 7200 秒硬界、原 UUID、报价/持有/密钥截止、费用与 W/I/F/S 均不变。每份完成的证明仍立即独立验真并保存。同一个运行容器可以跨宿主工具轮次继续等待；停止容器后不支持恢复原链/订单，不能把已保存分项称为已支持跨容器续跑。

`prepare`、`confirm_batch`、`accept_batch` 只有在结构化响应明确返回提交前的固定错误 `another delivery operation is in progress` 时，才沿既有 120 秒阶段上限等待重试，原 UUID 和参数不变。超时、网络异常、未知结果及其他拒绝直接失败，不自动重发。

付费交付真实证明实验已从 Actions 移除，不再提供 `delivery-live` job。宿主命令 `scripts/run-delivery-live.py` 仍可在本机执行；它核对宿主 Linux/x86_64，消费当前 HEAD 的 Linux/crypto/web 制品。不能凭容器目标架构证明没有 emulation，也不能把已停止的链称为可恢复。健康的同一运行只能在原容器、原链与原业务期限内继续等待；停止后若重新验收，必须创建完整新链、钱包、预算、订单和五份新 proof，保留旧 FAIL，不通过新 UUID 或期限掩盖原失败。

容器核对 package checksum、`BUILD-INFO.json`、当前 JS/WASM 和 build-input receipts，先以真实 Web 资源进程检查实测 package 的 libc。仅当日志实际证明 GLIBC 不兼容时，按当前 clean HEAD 和现有 release flags 重建 CLI/Core，并再次检查真实资源进程。package 的检查状态、实际使用的 binary 来源及摘要分别写入 `artifact-provenance.json`，不能用 bare binary hash 自证源码来源。随后调用固定 guest 安装器和官方 `build.sh`，核对 image/profile/ELF，生成配置，再由 native 子进程经既有 `--protected-config` 调用 verify-node 的 `delivery_protected_acceptance` helper。Web 资源进程检查不代表渲染验收。

输出位于 `.artifacts/vdp/protected-runs/<run-id>/`；可用 `--protected-run-dir` 指定另一个全新任务目录。公开导出目录是本轮 run 的 `public-export-<opaque>/`。其中包括逐项认证且当前摘要匹配的 receipts/metadata、原链公开观察、制品来源、资源状态和最终摘要。导出的 `progress.json` 只保留受控状态与合格清单，完整原生终态结果由摘要认证的 `native-result.json` 保留。

`verify-delivery-protected.py` 在停止本任务子进程、核对资源清理后写入 `native-result.json`。canonical 宿主入口等待 native 与 observer 退出，停止并移除自己的容器，再生成公开 `summary.json`。操作者须核对这些实际结果，并负责本任务留存的私有 run、配置、钱包和缓存；没有 CI 代为清理或发布验收收据。

observer 只导出固定字段投影 `restart-observer-summary.json`，包含受控状态、计数、条件布尔、相对 run/配置内容绑定与 script/prover/native-result 摘要，以及 supervisor 实际 wait 得到的两个退出码。原 native 全通过、observer 完整窗口全通过、两者真实 exit0 才能整体 PASS。result 自称 PASS、observer 尚未退出、缺窗或 INCONCLUSIVE 均不够。账户原始快照、RPC payload、私有 observer result/诊断不能导出。原生 get 的 proof deadline 诊断保持中性，同一句 Core 错误也可能来自 info30秒或 verify120秒；`node_proof_timeout_seconds=7200` 是 prove 配置，不单独证明具体耗时。

未登记、临时、私密或损坏材料不导出，也不妨碍其他已验真分项导出；整体仍为 FAIL，并写出安全摘要和 `public-directory`。任何 Node、证明、清理、资源或制品检查失败都不能标记整体 PASS。配置、钱包、原始文件和日志留在私有 run 内，不能上传整个 run 或 `native/public/`。

已准备好受限 sandbox 和全部精确制品时，也可以使用不构建、不下载或启动 Docker 的低层 `--protected-config`。配置 schema 为 `scripts/verify-delivery-protected.py` 的 `validate_config`；在本任务 `.artifacts/` 写入 `0600` 配置，所有摘要必须填实际值，不能沿用其他源码或旧 receipt：

```json
{
  "schema_version": 1,
  "source_commit": "<final 40-character commit>",
  "paths": {
    "repository": "/absolute/current/task/worktree",
    "binary": "/absolute/artifacts/vibeface",
    "core_binary": "/absolute/artifacts/vibeface-core",
    "crypto_module": "/absolute/artifacts/vibeface_secure.js",
    "prover": "/absolute/artifacts/vibeface-delivery-prover",
    "r0vm": "/absolute/artifacts/r0vm"
  },
  "sha256": {
    "binary": "<actual sha256>", "core_binary": "<actual sha256>",
    "crypto_module": "<actual sha256>", "crypto_wasm": "<actual sha256>",
    "prover": "<actual sha256>", "r0vm": "<actual sha256>", "profile": "<actual sha256>"
  },
  "elf_sha256": "<actual guest ELF sha256>",
  "caps": {
    "deposit": "10", "max_service_amount": "5",
    "source_gas_cap_wei": "100000000000000000",
    "provider_gas_cap_wei": "100000000000000000",
    "register_key_gas_cap_wei": "100000000000000000",
    "native_funding_wei_each": "10000000000000000000"
  },
  "publication_policy": {
    "watchdog_seconds": 60, "inclusion_seconds": 60,
    "finality_seconds": 10, "clock_skew_seconds": 5,
    "max_fee_per_gas": "3000000000", "priority_fee_per_gas": "1000000000"
  }
}
```

```sh
python3 scripts/run-delivery-live.py \
  --protected-config "$PWD/.artifacts/protected/config.json" \
  --protected-run-dir "$PWD/.artifacts/protected/run"
```

每次要求全新输出目录，动态部署原链并创建全新钱包、注册和两笔订单；不复用原钱包、witness 或 proof。也可使用 `verify-node.py --delivery-protected`，显式传匹配的 `--binary`、`--core-binary`、`--crypto-module`、`--artifacts`、`--delivery-config` 和可选 `--delivery-run-dir`。低层驱动在其 run 的 `public/` 保留逐份验真的五份 receipt、schema2 bundle、原链观察和 `progress.json`，但它本身不核验 bare binary 构建来源，也不启动独立 observer 或认证 E1；完整验收使用 canonical `--protected-package`。`--protected-selfcheck` 检查真实 predicate、合成 observer 事件、FD 监督和安全投影，不产生实际 proof 或完整 E1 窗口证据。

该运行只证明新的 4096 字节双单场景。它核对 S 离线后 nonce 不增、P 自动累计提款、R 实际读取，以及 S/R/P 真正重启、locked/off 后拒写与历史读取；不覆盖 UI 渲染、旧 fee5 同字节或最大容量、强制 reorg、nonce-consuming revert、临近截止和异常代币矩阵。这些仍需独立证据。
