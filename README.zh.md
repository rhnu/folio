# Folio

[English](README.md) | [简体中文](README.zh.md)

Folio 用于构建 Skyrim Papyrus 项目，也能检查、编辑和还原已编译的脚本。它读取 `folio.toml`，加载本地源码和声明依赖，检查 Skyrim Papyrus 和按项目启用的 [Reed 源码](docs/reed.md)，并为根项目生成 PEX。检查、构建、格式化、lint 和编辑器服务共享同一项目上下文。

## 快速开始

在 Windows x64 上，从 [GitHub Releases](https://github.com/RhNu/Folio/releases) 下载 `folio-<版本号>-windows-x64.zip`，解压出 `folio.exe`，将它所在的目录加入 `PATH`。这个文件同时提供命令行工具和语言服务器（`folio lsp`）。

使用以下命令创建并构建项目。

```powershell
folio new MyMod
cd MyMod
folio check
folio build
folio verify
```

`folio new` 创建清单和 `Source/Scripts` 下的起始脚本。要初始化已有目录，在该目录运行 `folio init --name MyMod`。项目命令从当前目录向上查找最近的 `folio.toml`；也可用 `--manifest-path <path>` 显式指定清单。

默认情况下，Folio 从 `Source/Scripts` 读取 `.psc`，将根项目的 `.pex` 写入 `Scripts`，并在 `.folio` 中保存可丢弃的缓存与构建记录。Papyrus 输出文件名保留源文件名的大小写，例如 `MyQuest.psc` 生成 `MyQuest.pex`。Papyrus 查找脚本时仍忽略大小写。依赖可以提供脚本声明或本地 Reed 模块。Folio 不向游戏目录部署文件。

## 实验性语言 Reed

在 `folio.toml` 中加入以下开关，即可单独使用 [Reed](docs/reed.md)，也可以和 Papyrus 混用。

```toml
[experimental]
reed = true
```

Folio 始终识别 `.psc` 文件。开启 Reed 后还会读取 `.reed` 文件，默认提供[数值、数组和角色工具](docs/reed.md#built-in-modules)。使用 `Forms`、`Strings` 等 SKSE 模块、动态掩码运算或带类型检查的 ModEvent 注册时，在 `[languages.reed]` 下设置 `skse = true`。项目仍需单独提供所用的 SDK 声明。Reed 配置项在后续版本中可能发生不兼容的变化。

一个 `.reed` 文件可以声明多个脚本。每个 `script` 对应一份 PEX，并声明该脚本的实例存储。`impl` 可以从其他文件补充方法，`module` 为调用方提供工具函数。Reed 使用大括号，名称区分大小写，支持块表达式和可空引用。Papyrus 只能访问显式导出的接口。迁移 Papyrus 实例字段时，可以用 [`@unmangled`](docs/reed.md#preserving-field-names) 保留它在 PEX 中的存储名。

Reed 在实验期内不承诺源码兼容。新版本可以替换或删除语法，无需保留旧写法。[语言设计原则](docs/reed.md#language-design-principles)强调用少量规则组合出常见操作，并沿用 Creation Kit 的命名习惯。

Reed 支持[数组字面量和字符串插值](docs/reed.md#array-literals-and-interpolation)。用 [`for` 循环](docs/reed.md#iteration)可以正序或逆序遍历数组和整数范围。用 `for let` 跳过空的对象槽位，用 [`items?[i]`](docs/reed.md#nullable-references) 安全读取单个元素。`for` 和 `while` 都支持 `break` 和 `continue`。

用 [`import extension`](docs/reed.md#extension-imports) 将模块函数或 Papyrus 全局函数的首个参数作为接收者。用 `in` 或 `!in` 做[成员判断](docs/reed.md#membership)，也可以判断整数是否在半开区间或闭区间内。用逗号串联多个[条件绑定](docs/reed.md#conditional-bindings-and-array-patterns)，用 [`??=`](docs/reed.md#nullable-references) 仅在当前值为空时赋值。

[`guard`](docs/reed.md#conditional-bindings-and-array-patterns) 可以让 `let` 绑定和布尔条件共用一个提前退出分支。数组模式可以绑定元素、用 `_` 忽略槽位，或用 `(player)` 匹配已有变量。`match` 分支可用 `if` 检查绑定的值。[`defer`](docs/reed.md#deferred-cleanup) 在退出作用域时执行清理。[`nameof` 和 `stateof`](docs/reed.md#checked-runtime-names) 可检查 Reed 与所选 Papyrus 声明中的回调和状态名称。空事件和无返回值函数以 `;` 结尾时会生成空实现。

用 [`match` 和枚举](docs/reed.md#match-and-enumerations)处理菜单选项，用 [`flags`](docs/reed.md#flags)组合和检查整数掩码。[有类型的 `form` 引用](docs/reed.md#typed-form-references)在每次读取时查询插件记录，结果可以为 `none`。

## 常用命令

| 命令                         | 用途                                      |
| ---------------------------- | ----------------------------------------- |
| `folio check`                | 检查语义与目标可行性，不写 PEX            |
| `folio build`                | 为根项目生成并发布 PEX                    |
| `folio fmt`                  | 检查两种语言的格式，使用 `folio fmt --write` 应用修改 |
| `folio lint`                 | 报告可配置的 Papyrus 代码建议                      |
| `folio tree`                 | 查看依赖与脚本提供者的选择                |
| `folio metadata`             | 描述解析后的项目，默认输出 JSON           |
| `folio verify`               | 核验最近一次成功构建及其产物              |
| `folio pex`                  | 检查、比较、反汇编、反编译和修改脚本      |
| `folio declarations list`    | 列出本地仓库中的声明                      |
| `folio lsp`                  | 启动语言服务器                            |

完成 `check` 后，`build` 在最终编码时仍可能发现额外的 PEX 布局限制。`folio verify` 按最近一次成功构建记录核对生成目录和输出文件摘要。

## 处理已编译的脚本

`folio pex` 可以直接读取文件、目录和 v104、v105 BSA 中的 Skyrim PEX 3.0 至 3.2。一次查询可指定多个路径，每份同名脚本都保留来源。BSA 只读，Folio 不打包，也不推断模组加载顺序。

```powershell
folio pex info Example.bsa --entry scripts/Quest.pex
folio pex dump Quest.pex --member Scene.OnUpdate
folio pex find Scripts --call RegisterForSingleUpdate
folio pex refs Scripts Example.bsa --plugin Example.esp --form-id 0x951
folio pex deps Quest.pex --resolve API.fdecl
folio pex check Scripts --format json
```

小范围修改可以先导出自包含的汇编文本，编辑目标指令后重新汇编。未改动的 Folio 汇编文本可逐字节还原原文件。用 `--syntax ck` 导出适合 CK 的 `.pas`，用 `normalize` 显式重建字符串表和二进制布局。

```powershell
folio pex disasm Quest.pex -o Quest.fpas
folio pex asm Quest.fpas -o Edited.pex
folio pex diff Quest.pex Edited.pex --source
```

用 `folio pex decompile Quest.pex -o Quest.psc` 还原源码。可用 `--resolve Quest.psc` 指定匹配的原始声明，也可提供声明包或用 `--project` 读取项目声明，补充参数默认值和事件类别。无法完整还原时输出 `.psc.partial` 阅读稿，保留原指令和原因。整份重编译时，将编辑后的完整 PSC 放入已配置依赖的项目源码目录，再执行 `folio build`。

只改一个函数时，先导出成员，编辑片段后在具备所需声明的项目里执行补丁命令。

```powershell
folio pex decompile Example.bsa --entry scripts/Quest.pex --member Scene.OnUpdate -o Edit.psc
folio pex patch Example.bsa --entry scripts/Quest.pex --member Scene.OnUpdate --source Edit.psc
```

补丁写入 `.folio/patches/<摘要>/Scripts/Quest.pex`。清理项目状态前，请另存需要保留的补丁。筛选、输出规则和限制见 [PEX 命令](docs/architecture/tooling.md#pex-tools)。

## 项目配置

清单只需填写项目名称和项目版本。清单本身没有格式版本，按当前编译器支持的字段和默认值解析，未知字段会报错。

```toml
[package]
name = "my-mod"
version = "0.1.0"
```

需要更改源码或输出目录时，使用 `[paths]`。默认目标 `skyrim-se` 使用 Skyrim Papyrus，生成带调试信息的 PEX。可选的 `[build]` 表支持 `target`、`debug-info` 和 `user-flags`。Papyrus 的调用行为在 `[languages.papyrus]` 中配置。示例见[清单设置](docs/architecture/project-model.md#manifest)。

API 依赖支持 PSC 目录（`psc`）、实验性的 PEX 目录（`pex`）、声明文件（`decl`）和全局本地仓库条目（`repo`）。后列依赖按整脚本覆盖前面的同名脚本，根项目源码优先于所有依赖。项目仍须自行提供所需的运行时实现。启用 Reed 后还可以通过 `kind = "reed"` 加载本地文件或目录中的[共享模块](docs/reed.md#sharing-module-sources)，将用到的实现编译进调用脚本。

模组的 PSC 目录可以直接使用，无需为其添加清单：

```toml
[[dependencies]]
name = "other-mod"
kind = "psc"
path = "../OtherMod/Source/Scripts"
```

`decl` 接受采用 schema 2 的 JSON 和二进制 `.fdecl` 声明文件。`repo` 在用户目录的 `.folio/repo` 下查找声明；绝对路径的 `FOLIO_HOME` 可改变该位置。CK 与 SKSE 声明应从自己的本地源码生成，并在项目中显式选择。PEX 目录依赖要求开启 `[experimental] pex-dependencies = true`，且只提供二进制中可还原的 API 事实。配置、生成命令和限制见[项目与依赖](docs/architecture/project-model.md)。

## 语言与编辑器支持

[Papyrus 语言参考](docs/papyrus.md) 整理 Skyrim 基线、[游戏方言差异](docs/papyrus/dialects.md)和[引擎语义](docs/papyrus/runtime.md)，并注明来源及尚未解决的规范问题。Folio 实现 `skyrim` Papyrus 方言和 `skyrim-se` 生成目标。Papyrus 源码与依赖声明允许带默认值的参数位于必填参数之前，并共享字面量默认值、属性形式和声明标志校验；语义分析检查词法作用域、转换、访问器权限和继承契约。[编译管线](docs/architecture/compiler.md) 说明当前实现。Folio 扩展和尚未完成的 CK／引擎验证仍明确记录在参考文档及[符合性路线图](docs/planning/roadmap.md#papyrus-conformance)中。[工具与编辑器服务](docs/architecture/tooling.md) 介绍格式化、lint、诊断、导航及语言服务器的项目模型。

客户端需要 VS Code 1.150.0 或更高版本。它识别 `.psc` 和 `.reed` 文件，提供文件图标、语法与语义高亮、带文档和来源链接的声明 hover、针对关键字、内置类型、字面量和运算符的离线 Skyrim 语言 hover、补全、签名提示、引用查询、继承导航、CodeLens、参数提示、Reed 推断类型提示、经过验证的项目符号重命名、符号搜索和格式化。Papyrus 语言 hover 在源码和只读 API 文档中提供字面量值、示例与 Creation Kit 参考链接。没有 PSC 源码的依赖以只读 API 声明视图打开。它优先使用配置的 Folio 可执行文件或目录，然后搜索 `PATH`。在 `editors/vscode` 运行 `npm ci` 和 `npm run package` 可打包客户端。VSIX 不包含 Folio 可执行文件。安装、设置、调试和发布方式见[扩展 README](editors/vscode/README.md)。

Reed 悬停文档解释关键字、注解、内置类型、字面量和运算符，并提供示例和语言指南链接。[调用详情](docs/reed.md#inspecting-a-call)展示内联决定、已知的等待行为和重复的 Form 查询。事件补全使用已选契约，快速修复可以生成缺失的 ModEvent 回调。扩展打开文件时立即提供 TextMate 语法高亮。发现候选 `folio.toml` 后，当前窗口才会启动一个语言服务器。可以直接打开包含多个 Mod 的上级目录，扩展会根据最近清单的源码目录和 Reed 开关判断脚本归属。所选 PSC 和共享 Reed 依赖也能使用项目语言服务。

项目加载期间即可查询文档大纲。首次搜索工作区符号时，扩展会发现尚未打开的项目，只索引源码声明，无需加载这些项目的 SDK。状态栏跟随当前文件，区分加载、后台检查和项目问题。项目级诊断显示在 `folio.toml` 下。语义分析就绪后刷新语义高亮、CodeLens 和内联提示。不同项目可以共享未变化的 SDK 声明，编辑器还会从 `FOLIO_HOME/cache/lsp`（默认 `~/.folio/cache/lsp`）读取之前会话缓存的已保存文件大纲和依赖声明。

## 开发指南

Rust crate 位于 `modules/<domain>/<crate>`，VS Code 客户端位于 `editors/vscode`。先阅读[架构总览](docs/architecture/overview.md)，再查看相关专题：

- [项目与依赖](docs/architecture/project-model.md)：清单、声明和提供者选择。
- [编译管线](docs/architecture/compiler.md)：分析、降级和 PEX 生成。
- [构建与产物](docs/architecture/build-artifacts.md)：指纹、缓存和输出发布。
- [工具与编辑器服务](docs/architecture/tooling.md)：CLI、LSP、格式化、lint 和仓库维护。

[AGENTS.md](AGENTS.md) 记录项目约束。公开配置或行为变化时，同步更新两个语言版本的 README 和所属专题。未完成工作与验证缺口集中在[路线图](docs/planning/roadmap.md)。

工作区跟随 Rust 稳定通道，并启用 rustfmt 和 Clippy。使用 [Rusteward](https://github.com/RhNu/Rusteward) 格式化 Rust 代码并执行质量检查。通过 `cargo install --git https://github.com/RhNu/Rusteward.git --locked rusteward` 安装，然后运行：

```powershell
cargo dev format --locked
cargo dev check --locked
```

格式化、Clippy、模块布局和外部单元测试模块检查采用 Rusteward 默认规则。`rusteward.toml` 保留项目现有的有效代码行数阈值：单文件超过 650 行时警告，超过 1,200 行时报错；行数警告不使检查失败。命令、配置和 CI 说明见[仓库维护](docs/architecture/tooling.md#repository-maintenance)。

## 许可与来源

Folio 使用 [GNU GPL version 3](LICENSE)。[声明生成](docs/architecture/project-model.md#generating-declarations) 说明本地 API 来源与归属信息。第三方 SDK、游戏脚本及其他资产仍须遵守各自的使用与分发条件。
