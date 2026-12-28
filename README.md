<div align="center">

# Vibeface

**Keep conversations with your Bots across devices. Send a Ticket to a computer you choose.**

[English](README.md) · [简体中文](https://github.com/leaperone/vibeface/blob/main/README.zh-CN.md)

[![CI](https://github.com/leaperone/vibeface/actions/workflows/ci.yml/badge.svg)](https://github.com/leaperone/vibeface/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/leaperone/vibeface?include_prereleases&label=release)](https://github.com/leaperone/vibeface/releases)
[![Platforms](https://img.shields.io/badge/platform-macOS%20arm64%20%7C%20Windows%20x64%20%7C%20Linux%20x64%20%7C%20Linux%20arm64-lightgrey)](packages/docs/install.md)

</div>

> [!NOTE]
> Vibeface distributes preview builds through the Hourly channel. Core is checked hourly. Client releases start daily at 18:00 Los Angeles time. Before the first stable release, protocol, data, and API changes do not preserve backward compatibility. Use the same version on all computers in your network.

## Contents

- [What you can do](#what-you-can-do)
- [Get started](#get-started)
- [Add another device](#add-another-device)
- [Public mesh](#public-mesh)
- [Privacy and permissions](#privacy-and-permissions)
- [Documentation](#documentation)
- [Build from source](#build-from-source)
- [Repository layout](#repository-layout)
- [Contribute](#contribute)
- [License](#license)

## What you can do

- Create a Bot for each project or role. Give it instructions and save long-term memory you want it to use.
- Open the same Bot on another authorized Node in your personal network. Each Node uses its own Agent and model access.
- Review a proposed Ticket in chat or create one directly in **工单**. Choose the computer, Agent and working directory before dispatch.
- Track the Ticket from the web, desktop or phone. Open its logs, cancel it or ask about the result in the linked conversation.

Bot conversations and Tickets use Codex, Claude Code or Antigravity. Install and sign in to the Agent on each computer that will use it. Project files, dependencies and logins stay on that computer.

## Get started

For a scripted or headless installation, follow the [Agent setup guide](packages/docs/agent-setup.md). It covers installation, initialization, network creation, invitations, code verification and resuming a pending join.

The shell steps below are for Apple Silicon Macs and Linux x64 or ARM64 with glibc. For Windows x64, see [installation](packages/docs/install.md).

1. Install the hourly build. The installer selects and verifies the complete package for your platform:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/leaperone/vibeface/main/install.sh | bash -s -- --channel hourly --install-root "$HOME/.local/share/vibeface" --bin-dir "$HOME/.local/bin"
   export PATH="$HOME/.local/bin:$PATH"
   vibeface --version
   ```

2. Run the Node, the service that connects this computer to Vibeface:

   ```sh
   vibeface
   ```

3. Open `http://localhost:4790` in the browser on that computer.
4. Create your personal network. Download the recovery file and keep its password somewhere safe.
5. Open **设备与节点** in the web app, select the computer and click **探测代理**. Enable the Agent under **执行代理开关**. For project work, save an allowed root directory on the target computer.
6. In **Bot 对话**, create a Bot with that Agent and send a test message. To run work, review the Ticket draft and click **确认并派发**. You can also create an independent Ticket in **工单**.

The default data directory is `~/.vibeface`. The first run initializes only a missing or empty directory. See the [quick start](packages/docs/quick-start.md) for the full walkthrough.

Add `~/.local/bin` to your shell configuration to use `vibeface` in new terminals. For an existing installation, use `vibeface update` for updates and `vibeface service` to manage the background service. Do not run the installer again. See [installation and updates](packages/docs/install.md) for update configuration and other installation options.

With Node.js 22 or newer, you can also install the CLI from npm with `npm install -g @leaperone/vibeface@hourly`. npm manages updates for that installation. Use `@hourly` for the public preview channel. `@latest` is reserved for Stable.

## Add another device

On a management device, go to **设备与节点** and click **添加设备**. Scan the QR code or paste the one-time link in your new client. To add a Node, open its local setup page and choose **加入已有网络**. If you saved the link in a private file, you can also run this on the new computer.

```sh
vibeface join - --name 'second-computer' < invitation.txt
```

On the management device, select the request and click **显示安全码**. Approve only if the device and six-digit codes match. See [first-time setup](packages/docs/onboarding.md) for details.

## Public mesh

Every Node joins one public mesh by default: it announces a signed record with its device ID, direct addresses, home relay and the roles it offers, and keeps every other Node's record. The official public node is an ordinary Node outside every personal network and the default bootstrap node. It also runs an open relay and browser access, each with small limits. Its device ID, UDP address and relay are pinned in [`config/public-bootstrap.json`](config/public-bootstrap.json):

```text
vibeface://node/<issuer>?addr=84.54.3.78:4792&relay=http://node.vibeface.dev:3340
```

New personal Nodes use it for discovery. To add a specific relay, pass `--relay <URL>` during initialization. Check `home_relays[].connected` in `vibeface mesh status --json` to verify the connection. `https://app.vibeface.dev` connects straight to its browser access address, `gateway_url` (`https://node.vibeface.dev:4792`), and reaches your Node through it by device ID; you can switch to your own Gateway in the connection settings, and LAN connections remain preferred. It forwards ciphertext and sees addresses, device IDs and traffic volume, not content. Use `--no-mesh` during first initialization to stay off the mesh, or `--bootstrap <node link>` to join through the first Node you know (`vibeface mesh share` prints a running Node's link). See [The mesh](packages/docs/node.md#全网) for configuration, visible metadata, and connection limits. Joining a personal network still requires an invitation and approval.

## Privacy and permissions

- You approve each device that joins your private network. Only add devices you trust.
- Connections are encrypted. A public node forwards encrypted traffic without becoming a member of your network.
- Keep secrets out of Bot settings, memory, chat and Tickets. Authorized Nodes share these records.
- Approved computers and your chosen model service process task content. Connection encryption does not encrypt files on disk.
- Dispatching a Ticket lets the Agent run commands and change files with host permissions. An allowed root only limits the starting directory.
- If a task result is unknown, check the original task before sending it again. Syncing history never starts old tasks.

Read the [privacy and security guide](packages/docs/privacy-security.md) before enabling access to your projects.

## Documentation

Detailed guides are currently in Chinese.

| Guide | Use it to |
| --- | --- |
| [Quick start](packages/docs/quick-start.md) | Install Vibeface and finish the first conversation. |
| [User guide](packages/docs/user-guide.md) | Manage Bots, memory, Tickets and computers. |
| [Terminal client](packages/docs/cli.md) | Work with Bots and Tickets from the terminal. |
| [Product overview](packages/docs/overview.md) | Understand what Vibeface does and its limits. |
| [Agent support](packages/docs/bot-and-execution.md) | Configure Agents for conversations and Ticket execution. |
| [History sync](packages/docs/history-sync.md) | See what syncs and how to continue on another computer. |
| [Installation and updates](packages/docs/install.md) | Manage packages, background services, and updates. |
| [Troubleshooting](packages/docs/troubleshooting.md) | Diagnose connection and task problems. |
| [Node reference](packages/docs/node.md) | Configure connections, Agents, and recovery. |
| [CI](packages/docs/ci.md) | Find the checks for a change. |

[File delivery](packages/docs/paid-delivery.md) is experimental and off by default. Paid delivery uses a local test chain, with no real assets.

## Build from source

Set up the [source build tools](packages/docs/releasing.md#源码构建工具) before building and packaging Core and CLI.

```sh
bash scripts/build-web-crypto.sh
bash scripts/build-web.sh
bash scripts/package-node.sh
```

The native GPUI Desktop uses the separate pinned toolchain and platform libraries in `.github/actions/native-desktop/action.yml`. The repository contains six apps: Web, CLI, Core, Desktop, Mobile, and the independent website.

The platform package is written to `.artifacts/packages/`. See [source setup](packages/docs/quick-start.md#从源码准备当前版本) for running it and [release instructions](packages/docs/releasing.md) for packaging details.

## Repository layout

```text
.
├── apps/
│   ├── app/         # Web app
│   ├── cli/         # Command line
│   ├── core/        # Node service
│   ├── desktop/     # Native GPUI desktop app
│   ├── mobile/      # iOS and Android apps
│   └── www/         # Public website
├── crates/          # Shared Rust libraries
├── packages/
│   ├── client/      # Shared app client
│   ├── docs/        # User and developer guides
│   ├── secure-native/ # Rust crypto bindings for the mobile apps
│   └── theme/       # Shared styles
├── config/          # Official public node address
├── contracts/       # Experimental file delivery contracts
├── deploy/          # Container deployment for the official services
├── scripts/         # Build, package, and verification tools
├── tests/           # Fixtures and end-to-end tests
└── install.sh       # Package installer
```

## Contribute

Open an [Issue](https://github.com/leaperone/vibeface/issues) with your platform, `vibeface --version`, and the relevant `vibeface status` output. Remove credentials and personal data before sharing logs.

For a pull request, start from `main`, use a separate branch, and run the checks that match your changes. See [CI](packages/docs/ci.md) for the required checks.

## License

Vibeface's original source does not include a `LICENSE` file yet. Until a license is published, all rights to that source are reserved.

Third-party files retain their own licenses. In `contracts/delivery/vendor/`, the two Groth16 verifier implementations are licensed under GPL-3.0, the other RISC Zero files under Apache-2.0, and OpenZeppelin's `SafeCast.sol` under MIT. See each file's license header. The reservation above does not replace those licenses or waive obligations when using or distributing the vendored contracts.
