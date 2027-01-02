---
title: 官方服务部署
description: 用已完成的独立 Core、App 或 WWW Release 更新对应官方服务。
---

# 官方服务部署

Core、Web App 和 WWW 完整发布后，各自的 Release workflow 自动从 main 派发对应部署并等待终态。部署只使用精确 Tag、最终 `release.json` 和校验过的资产，不重新编译产品，不选择未完成版本或可变 `latest`。

| 目标 | Tag | 部署入口 |
| --- | --- | --- |
| `node` | `core-v<version>` | `deploy-node.yml`，只更新官方公共 Node |
| `app` | `app-v<version>` | `deploy-app.yml`，只更新静态 Web App |
| `www` | `www-v<version>` | `deploy-www.yml`，只更新官网 |

各服务版本独立，不再提供 `all` 或 Product 批次。手动补部署时先检查计划：

```sh
python3 scripts/deploy.py plan --service node --tag 'core-v<version>'
python3 scripts/deploy.py release --service node --tag 'core-v<version>'
```

将目标与 Tag 前缀一起改为 `app` 或 `www` 可部署对应服务。CLI 的 `release` 派发 `apply=true`；UI 手动运行默认 `apply=false`，会验证、构建容器并演练，不触碰主机。只有 main 能执行生产激活。每个入口固定目标，共用 `deploy-services.yml` 的全局激活锁，后续请求不会取消已在进行的激活。

Node 使用 Core 的 x86_64 Linux 归档。部署前先在 runner 练习从线上正在运行的 Core（只验证不部署时用上一份完整 Core）到候选版的升级，确认原身份和数据保留，再请求线上 Node 的维护租约、备份与激活。失败遵守原有 journal/回滚流程，不以程序回退代替业务数据恢复。

官方 Node 只有一个容器、一份身份和数据目录，前面没有代理。从旧容器停止到新容器开始监听，网关会拒绝连接，这段时间包括停机收尾、离线备份和容器启动。日志里的 `host_readiness` 主要在等 Docker 的首次健康检查，通常长于实际中断。已接入的 Node 会自动重连，间隔见[节点间 RPC](node-protocol.md#节点间-rpc)。

同一 `DATA_EPOCH` 下，部署预检只读比较线上数据库和目标 Core 的表结构。缺少对象时，默认在维护租约和停机前拒绝激活，输出所需 SQL。旧版 Core 启动时严格检查表名，部署也要求旧容器仍在运行。不要单独停机补表再重启旧版。

如果全部变更都是新表及其索引，先审核前后版本与每条 SQL，取得该次维护授权，再使用预检给出的摘要。摘要绑定前后源码提交及全部语句。自动发布不传这个参数。

```sh
python3 scripts/deploy.py release --service node --tag 'core-v<version>' --schema-approval '<sha256>'
```

部署会在 runner 上演练同一次离线升级。正式激活在维护租约下停机，获取数据锁并校验备份，再以 Node 账号在一个事务内核对结构、建表和校验数据库，然后启动新版。备份保留到下一次成功切换。若激活失败，只有结构吻合且所有新表仍为空时才自动撤销新增对象。已有新记录或结构异常时，保留数据并先对账，禁止直接覆盖数据库。

加列、修改派生投影、旧表加索引都不能使用此授权入口。上下版本的 `DATA_EPOCH` 不同时也不能用它。普通升级仍按原有流程处理，`scripts/schema_additive.py check` 仅供比较源码差异。

App/WWW 消费各自静态 component，校验文件摘要与 CSP 后包装为静态容器。App 浏览器直接连接官方 Node 网关，不由 App 容器转发 Node API。线上配置、SSH 身份和地址保存在部署 environments，不写入发布制品。

核对对应 Actions 的最终结果、容器镜像摘要、实际版本和健康状态。Node 还需确认设备身份与浏览器接入/relay 行为，App/WWW 需读回 HTTPS 状态、静态页面和版本头。派发成功或上传完成不等于上线成功。请求结果未知时先按精确 Tag 与执行意图对账，再决定是否重跑。

容器、TLS、主机目录权限和维护流程见[部署配置](deployment.md)与仓库 `deploy/README.md`。
