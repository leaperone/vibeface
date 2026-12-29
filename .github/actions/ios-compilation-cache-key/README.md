# iOS 归档编译缓存

GitHub 托管的 iOS 构建按 Xcode 构建版本、runner 架构、`pnpm-lock.yaml` 和 `apps/mobile/package.json` 匹配缓存。预热和发布都在安装工作区依赖前计算键。

- `prewarm-mobile.yml` 在相关文件推入 main 时查询缓存。未命中时归档 `Pods-Vibeface`，只保存 Xcode 编译缓存目录。缓存被淘汰或托管镜像更换 Xcode 后，下一次匹配的 main 推送会重新预热。
- `release-ios.yml` 仅在 GitHub 托管的 macOS runner 上读取缓存。精确命中后，Xcode 会再按各编译任务的实际输入决定是否复用。未命中时按原流程归档。签名、导出和制品校验照常执行。
- 评估收益时同时查看恢复缓存所用时间、Xcode 的 `cacheable tasks` 命中统计和 `iOS device archive` 耗时。缓存下载成功并不代表编译任务命中。

手动发布默认使用 Hayabuild。要使用上述缓存，在手动发布入口选择 `macos_mode=github`。Hayabuild 和本机构建沿用各自的缓存。
