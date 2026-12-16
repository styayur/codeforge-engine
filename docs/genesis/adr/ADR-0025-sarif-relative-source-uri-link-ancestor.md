# ADR-0025：SARIF 相对源 URI 的链接祖先收口（最深存在祖先 canonicalize + 包含判定）

> 状态：已实施（本 ADR 与 `source_path` 改动、回归测试同一提交）。**wire 行为不变**：合法的仓库相对 URI（含尚不存在于磁盘的叶子）逐字按原样返回为 `diagnostic.file`/`AnalysisStep.file`；只新增一条**拒绝**分支——当相对 URI 的最深存在祖先经 `canonicalize` 解析后落在仓库根之外时拒绝导入。绝对 URI 分支不变。
> 触发来源：[SECURITY_MODEL](../SECURITY_MODEL.md) §3 的 PB-08 行（`crates/codeforge-core/src/external.rs` `source_path` 只对绝对 URI 做符号链接校验）。该行 2026-12-16 逐读者复核后记为**潜在/纵深防御**（唯一磁盘读者 `read_source_within` 已被 PB-07c 加固），并明确「彻底在导入点收口需**先立 ADR 再实施**」。本 ADR 即那个先行设计；实施条件「缺 runner 证据」已于 2026-12-16 随网络/CI 恢复解除（unix 侧可取真实 symlink 证据）。

## 背景

1. **导入点只校验绝对 URI**：`source_path`（`crates/codeforge-core/src/external.rs:263-314`）把不可信 SARIF 的 `artifactLocation.uri` 解码、去 `file://`、处理 Windows `/C:` 后，分两支：
   - 绝对支（`:292-299`）：`path.canonicalize()`（**要求存在**）后 `strip_prefix(root)`，越界或不可用一律 `invalid`。
   - 相对支（`:300-302`）：**原样返回** `path`，只经 `:303-312` 的词法校验——组件须全为 `Component::Normal`，故 `..`/绝对/空/含 `:` 或 `\0` 被拒，但**不解析符号链接**。
2. **`root` 在调用前已 canonicalize**：`import_bytes` 在 `:75` 先 `root.canonicalize()?`，再于 `:77`（`diagnostic.file`）与 `:140`（`AnalysisStep.file`）调用 `source_path`。故相对支的收口可直接以 canonical `root` 为包含基准。
3. **当前无读取预言机（本项为潜在）**：`source_path` 产出的 `diagnostic.file`/`AnalysisStep.file` 在全仓**仅一处**被当作磁盘路径读取——`baseline::fingerprint_diagnostic` → `read_source_within`（`crates/codeforge-baseline/src/lib.rs:740-751`）。该函数对 `repository_root` 与 `candidate` 各 `canonicalize` 后用 `codeforge_protocol::path::path_within` 证明包含、否则返回 `source=None`（PB-07c 已加固）。其余用途皆为展示/标识/SARIF 再导出（`protocol::path_to_sarif_uri`）。**故今天不存在可被直接利用的读取缺口**，本 ADR 收口的是导入点的纵深防御，而非修复在飞可利用漏洞。
4. **返回形态被既有契约钉死为「相对标识符」**：回归 `standard_codeql_sarif_import_keeps_path_evidence_and_no_fix_authority`（`external.rs:343`）断言 `diagnostics[0].file == PathBuf::from("src/a b.rs")`——**相对**路径，且 root 是**空 tempdir**（`src/` 不存在）。这排除了「把相对支改为返回 canonical 绝对路径」的方案：那会改变 `diagnostic.file` 形态、破坏该断言、并影响 SARIF 再导出的标识。
5. **本机已证实可复现植链场景**：`mklink /J`（Windows 无需管理员）可在被分析仓库内植入指向根外的目录联接，`symlink_metadata().is_symlink()` 可识别；unix 侧用 `std::os::unix::fs::symlink_dir`。fleet `atomic_write` 写侧（`89aad0e`）已用同款植链断言本地跑绿，证明该测试模式在 Windows 本机非空过。

## 决策

1. **在相对支新增「最深存在祖先」包含门**：对 `root.join(&path)` 做 `canonicalize`；若不存在则沿 `parent()` 上溯，直到首个能 `canonicalize` 的祖先（**上溯止于 `root` 本身**，`root` 必存在）。对该祖先做 `strip_prefix(root)`，越界即 `invalid("source URI escapes repository through a linked ancestor")`。
2. **保留返回形态为原始相对 `path`**：门通过后仍返回解码后的相对 `path`（如 `src/a b.rs`），**不**返回 canonical 绝对路径。理由见背景 4——标识容忍与既有断言都要求相对形态。门是**附加的拒绝**，不是对合法路径的改写。
3. **容忍不存在的叶子与中间目录**：上溯逻辑使「`src/a b.rs`（空 root）」与「`newdir/secret.rs`（`newdir` 不存在）」都最终在 `root` 处 canonicalize 成功、`strip_prefix(root)` 得空串、判定为界内而**通过**。即标识可命名尚未落盘的文件——与背景 4 的契约一致。
4. **只拒绝「解析后落在根外」**：仓库**内部**的合法符号链接（`link/inside.rs`，`link → root/other`）canonicalize 后仍在 root 内、通过。门只在最深存在祖先越出 root 时拒绝，最小化误拒。
5. **绝对支不变**：`:292-299` 已 `canonicalize` + `strip_prefix`，本 ADR 不触碰。
6. **不改 `read_source_within`**：它已在 PB-07c 加固；本 ADR 在导入点**额外**收口，构成两道独立门，而非替换下游门。

## 后果

- **能力**：不可信 SARIF 用一个相对 URI 穿过被分析仓库内指向根外的符号链接/目录联接时，导入在 `source_path` 即被拒，`diagnostic.file` 不再可能是根外路径。纵深防御从「仅下游读者加固」升级为「导入点 + 下游读者两道门」。
- **未变**：合法相对 URI（含不存在叶子）的返回形态、绝对支、词法 `Component::Normal` 校验、`safe_fix`/`fixes` 清除、SARIF 再导出全部逐字不变；既有两条导入回归（`standard_codeql_sarif_import_…`、`rejects_traversal_schemes_malformed_and_oversize_evidence`）继续成立。
- **代价**：每条相对 URI 导入多一次（最坏沿 parent 上溯的）`canonicalize`；上溯深度受 root 内路径层数限制，且 root 必存在，循环必然终止。开销可忽略。
- **残留缺口（不因本单元闭合）**：
  - **TOCTOU**：门在导入时 canonicalize，与下游 `read_source_within` 的读取之间存在窗口；门与读各自 canonicalize 但非原子。该 bind→open 之间的 TOCTOU 归 [ADR-0010](ADR-0010-evidence-export-correlation.md) / ADR-0013 决策 11 的既定口径，本 ADR 不闭合它。
  - **`AnalysisStep.file` 与 `diagnostic.file` 同源同门**：二者都经 `source_path`，故门同时覆盖；但**未**逐一追踪 `AnalysisStep.file` 是否另有磁盘读者（复核记为「仅 `read_source_within` 一处读 `diagnostic.file`」，`AnalysisStep.file` 的读者面未在本单元穷尽）。

## 替代方案

1. **相对支改为返回 canonical 绝对路径**：否决。破坏背景 4 的相对标识契约与 `external.rs:343` 断言，并改变 SARIF 再导出形态；且对不存在叶子无法 canonicalize（空 tempdir 即反例）。
2. **维持现状（仅靠下游 `read_source_within` 加固）**：否决为**最终态**。虽然今天无读取预言机（背景 3），但导入点是信任边界，`diagnostic.file` 是内存中由不可信输入产生的值；任何**未来**新增的、不经 canonicalize 直接 `fs::read` 的读者都会立刻成为预言机。在信任边界处收口是纵深防御的应有之义，且实施条件（runner 证据）已具备。
3. **在 `source_path` 之外加一道独立校验函数**：否决。`source_path` 已是两个调用点（`:77`/`:140`）的唯一归口，就地收口覆盖最全；另立函数会留下「忘了调用」的旁路。
4. **把 `vendor/**` 或整个 `external.rs` 加入扫描忽略**：与本项无关（本项是源码收口，非扫描处置），不适用。

## 实施

- `crates/codeforge-core/src/external.rs` `source_path` 相对支（`:300-302`）：新增最深存在祖先 canonicalize + `strip_prefix(root)` 门；上溯止于 `root`；越界拒为 `invalid`。绝对支与 `:303-312` 词法校验不变。
- 回归测试：在 `external.rs` `mod tests` 新增一条，于被分析仓库内植入指向根外的目录链接（unix `symlink_dir`／Windows `mklink /J`），断言穿过的相对 URI 导入被拒，且根外目标未被读取；同时保留「合法相对叶子在空 root 下仍通过」的既有断言不被破坏。
- 文档：README ADR 索引新增本条；SECURITY_MODEL §3 PB-08 行标记导入点收口（保留 TOCTOU 余项）；EXECUTION_STATE §7 与 ACCEPTANCE_MATRIX 相应项更新。

## 未验证

- ~~**unix 侧真实 symlink 样本待 runner**~~ **已回填（2026-12-16，CI run `49749424298` @ `587effb`）**：ubuntu job `153256860712` 日志逐字含 `test external::tests::relative_source_uri_cannot_escape_through_a_linked_ancestor ... ok`（unix `symlink_dir` 真实植链、非 junction），同 run ubuntu **281/0/3**、windows job `153256860605` **284/0/3**（与本机 GNU 逐字相同），三 job 全 `success`。本机 Windows 以 `mklink /J` 的拒绝断言此前已跑绿；两侧各有真机证据、不互推。同 run 一并回填了 fleet `atomic_write`（`evidence_write_refuses_a_report_directory_that_is_a_link_to_outside`）与工作区写点/预览（`write_artifact_rejects_a_linked_directory_pointing_outside`、`preview_rejects_symlink_escape`、`rejects_symlink_escape_from_workspace`）的 unix 侧，见 EXECUTION_STATE §7 ⑤/⑦ 与 SECURITY_MODEL §3。
- **TOCTOU 窗口未闭合**：导入门与下游读取之间的竞态归 ADR-0010/0013，本 ADR 不取证据。
- **`AnalysisStep.file` 的完整读者面未穷尽**：本单元只确证 `diagnostic.file` 的唯一磁盘读者是 `read_source_within`；`AnalysisStep.file` 是否另有不经 canonicalize 的读者未逐面复核。
- **性能影响未实测**：每条相对 URI 多一次（最坏上溯的）`canonicalize`，判断为可忽略但未在真实大规模 SARIF 上计时。