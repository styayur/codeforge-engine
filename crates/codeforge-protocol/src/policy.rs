//! Unified permission policy shared by every CodeForge entry point.
//!
//! # Trust direction
//!
//! Authorization flows **inward from the host**, never outward from the
//! repository. Two layers are consulted, and only the first can open a door:
//!
//! 1. **Trusted grants** live outside the analyzed repository: the host session
//!    environment (`CODEFORGE_ALLOW_WRITE`/`_EXECUTE`/`_PUBLISH`,
//!    `CODEFORGE_ALLOW_PROGRAMS`, `CODEFORGE_GRANT_WORKSPACES`), a trusted TOML
//!    file resolved from `CODEFORGE_POLICY_FILE` or the platform configuration
//!    directory, and whatever an embedding caller passes in programmatically.
//!    Each grant is bound to a workspace prefix, a set of permission levels and,
//!    for `Execute`, the set of programs it may run.
//! 2. **Repository policy** (`<root>/.codeforge/policy.toml`) ships with
//!    untrusted repository content, so it is read as a *restriction* only: it may
//!    deny a level or narrow the program set. A `true` found there is ignored,
//!    and [`PolicyDecision::ignored_self_grants`] records that the repository
//!    attempted to authorize itself so evidence can show it.
//!
//! `Read`, `Analyze` and `Prepare` are open unless something denies them.
//! `Write`, `Execute` and `Publish` stay closed until a trusted grant opens them
//! for *that* workspace; a grant bound to one workspace never leaks to another.
//! Permission is always evaluated before any write or process spawn.
//!
//! One inheritance rule: a caller that executes a *copy* of a workspace (a fleet
//! sandbox, an `optimize` candidate tree) loads the source workspace's
//! [`RepositoryPolicy`] and hands it to
//! [`PolicyEngine::explain_with_repository`]. A copy carries no `.codeforge`
//! directory, so without that hand-down the repository's ceiling lapses exactly
//! where the engine is about to mutate a tree on the repository's behalf.
//!
//! # The two `Execute` questions
//!
//! `require(root, Execute, None)` asks the generic question: may this workspace
//! run processes at all? `require(root, Execute, Some(program))` asks the
//! specific one: is *this program* authorized? A non-empty program allow-list
//! must not reject the generic question, otherwise a host that narrowed the list
//! could not run anything, so the list is only consulted when a program is named.
//! Callers that spawn a command ask the generic question up front and the
//! specific one per command; see [`codeforge_verification::CommandSpec`].

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::path::{path_might_be_within, path_within, program_matches_designation, same_program};

/// Sentinel in a trusted program set that authorizes any program.
pub const ANY_PROGRAM: &str = "*";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PermissionLevel {
    Read,
    Analyze,
    Prepare,
    Write,
    Execute,
    Publish,
}

impl PermissionLevel {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Analyze => "analyze",
            Self::Prepare => "prepare",
            Self::Write => "write",
            Self::Execute => "execute",
            Self::Publish => "publish",
        }
    }

    pub fn parse(label: &str) -> Option<Self> {
        match label.trim().to_ascii_lowercase().as_str() {
            "read" => Some(Self::Read),
            "analyze" => Some(Self::Analyze),
            "prepare" => Some(Self::Prepare),
            "write" => Some(Self::Write),
            "execute" => Some(Self::Execute),
            "publish" => Some(Self::Publish),
            _ => None,
        }
    }

    /// Levels that remain closed until a trusted grant opens them.
    pub const fn needs_grant(self) -> bool {
        matches!(self, Self::Write | Self::Execute | Self::Publish)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyError {
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for PolicyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for PolicyError {}

/// Machine-readable reason for a decision, so evidence and tests can assert on
/// *why* something was refused rather than string-matching a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionReason {
    /// Granted by the trusted layer, no restriction hit.
    Granted,
    /// Read/analyze/prepare level, open by default.
    OpenByDefault,
    /// Repository policy explicitly denied this level.
    RepositoryDeniedLevel,
    /// No trusted grant opens this level for this workspace.
    NotGranted,
    /// Level is granted but the named program is not in the trusted scope.
    ProgramNotAuthorized,
    /// Program is trusted but repository policy narrowed it away.
    ProgramDeniedByRepository,
}

impl DecisionReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Granted => "granted",
            Self::OpenByDefault => "open_by_default",
            Self::RepositoryDeniedLevel => "repository_denied_level",
            Self::NotGranted => "not_granted",
            Self::ProgramNotAuthorized => "program_not_authorized",
            Self::ProgramDeniedByRepository => "program_denied_by_repository",
        }
    }
}

/// Where a trusted grant came from. Recorded in decisions so exported evidence
/// can name who authorized a side effect.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GrantSource {
    /// Host session environment variables.
    SessionEnv,
    /// Trusted configuration file resolved outside the analyzed repository.
    TrustedFile(PathBuf),
    /// Supplied in-process by the embedding host (library caller, desktop app).
    HostSession,
}

impl GrantSource {
    pub fn label(&self) -> String {
        match self {
            Self::SessionEnv => "host-session-env".to_owned(),
            Self::TrustedFile(path) => format!("trusted-file:{}", path.display()),
            Self::HostSession => "host-session-api".to_owned(),
        }
    }
}

/// One trusted authorization: which workspaces, which levels, which programs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    source: GrantSource,
    /// Canonicalized workspace prefixes. Empty means "any workspace this host
    /// session opens", which is how a plain `CODEFORGE_ALLOW_*` grant behaves.
    workspaces: Vec<PathBuf>,
    levels: BTreeSet<PermissionLevel>,
    programs: BTreeSet<String>,
}

impl Grant {
    pub fn new<I, J, P>(
        source: GrantSource,
        workspaces: impl IntoIterator<Item = PathBuf>,
        levels: I,
        programs: J,
    ) -> Self
    where
        I: IntoIterator<Item = PermissionLevel>,
        J: IntoIterator<Item = P>,
        P: AsRef<str>,
    {
        Self {
            source,
            workspaces: workspaces
                .into_iter()
                .map(|workspace| canonical_root(&workspace))
                .collect(),
            levels: levels.into_iter().collect(),
            programs: programs
                .into_iter()
                .map(|program| program.as_ref().to_owned())
                .collect(),
        }
    }

    pub fn source(&self) -> &GrantSource {
        &self.source
    }

    pub fn workspaces(&self) -> &[PathBuf] {
        &self.workspaces
    }

    pub fn levels(&self) -> &BTreeSet<PermissionLevel> {
        &self.levels
    }

    pub fn programs(&self) -> &BTreeSet<String> {
        &self.programs
    }

    fn applies_to(&self, root: &Path) -> bool {
        // Defense in depth: a file that lives inside the repository being
        // analyzed is repository content no matter what `CODEFORGE_POLICY_FILE`
        // says, so it may never carry authority over that repository.
        //
        // This check has to fail closed, so it uses the conservative predicate:
        // `canonicalize` cannot resolve a document that does not exist yet, and a
        // strict comparison would then report an in-workspace document as outside
        // the canonicalized root and hand that document authority. The document
        // path is resolved as far as the filesystem allows so that both sides of
        // the comparison carry one spelling.
        if let GrantSource::TrustedFile(path) = &self.source
            && path_might_be_within(root, &canonical_document_path(path))
        {
            return false;
        }
        self.workspaces.is_empty()
            || self
                .workspaces
                .iter()
                .any(|workspace| path_within(workspace, root))
    }
}

/// Union of the programs a set of grants authorizes for `Execute`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ProgramScope {
    /// Nothing is authorized to run.
    #[default]
    None,
    /// Any program is authorized (trusted grants only; `*` is never honored
    /// from repository policy).
    Any,
    /// Exactly these programs are authorized.
    Listed(BTreeSet<String>),
}

impl ProgramScope {
    fn absorb(&mut self, programs: &BTreeSet<String>) {
        if programs.contains(ANY_PROGRAM) {
            *self = Self::Any;
            return;
        }
        if programs.is_empty() {
            return;
        }
        match self {
            Self::None => *self = Self::Listed(programs.clone()),
            Self::Listed(existing) => existing.extend(programs.iter().cloned()),
            Self::Any => {}
        }
    }

    /// Whether `program` may run when asked under `level`.
    ///
    /// `None` means the host stated no list *for that level*. For a
    /// grant-required level (`Write`/`Execute`/`Publish`) that is a denial — the
    /// caller must name what may run. For an open-by-default level (`Read`,
    /// `Analyze`, `Prepare`) it is simply unbound, so read-only enrichment keeps
    /// working without an execution grant.
    ///
    /// Listed entries match through [`same_program`]: one executable admits its
    /// spelling variants, a bare name never stands in for a resolved path.
    pub fn admits(&self, program: &str, level: PermissionLevel) -> bool {
        match self {
            Self::None => !level.needs_grant(),
            Self::Any => true,
            Self::Listed(listed) => listed
                .iter()
                .any(|candidate| same_program(candidate, program)),
        }
    }

    /// Stable description for evidence output.
    pub fn describe(&self) -> String {
        match self {
            Self::None => "none".to_owned(),
            Self::Any => "*".to_owned(),
            Self::Listed(listed) => listed.iter().cloned().collect::<Vec<_>>().join(","),
        }
    }
}

/// The complete trusted view for one process: grants from env, trusted files and
/// the embedding host. Deliberately snapshotted once so that the authority in
/// force cannot drift mid-session and can be written into evidence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Authorization {
    grants: Vec<Grant>,
}

impl Authorization {
    /// An authorization that opens nothing beyond the read levels.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Reads the ambient host environment and trusted configuration files.
    pub fn ambient() -> Self {
        let mut grants = Vec::new();
        // Combining flags from one host configuration with scopes from
        // another can accidentally broaden a grant.
        if conflicting_host_namespaces(|key| std::env::var_os(key).is_some()) {
            return Self { grants };
        }
        if let Some(grant) = session_grant_from_env() {
            grants.push(grant);
        }
        for path in trusted_config_paths() {
            let content = std::fs::read_to_string(&path).unwrap_or_default();
            // A malformed or over-privileged trusted file authorizes nothing;
            // failing closed is safer than partially honoring it.
            if let Ok(parsed) = Self::from_trusted_toml(&content, &path) {
                grants.extend(parsed.grants);
            }
        }
        Self { grants }
    }

    pub fn with_grants<I: IntoIterator<Item = Grant>>(grants: I) -> Self {
        Self {
            grants: grants.into_iter().collect(),
        }
    }

    /// Builds a single host-supplied grant bound to `root`. Convenience for
    /// embedding callers and tests that must not touch the process environment.
    pub fn for_workspace<I, J, P>(source: GrantSource, root: &Path, levels: I, programs: J) -> Self
    where
        I: IntoIterator<Item = PermissionLevel>,
        J: IntoIterator<Item = P>,
        P: AsRef<str>,
    {
        Self::with_grants([Grant::new(source, [root.to_path_buf()], levels, programs)])
    }

    /// Parses the trusted out-of-repository configuration document.
    ///
    /// Unknown keys and unknown level names fail the whole document closed: a
    /// typo must not silently downgrade to a narrower or wider grant set than the
    /// operator intended.
    pub fn from_trusted_toml(content: &str, path: &Path) -> Result<Self, PolicyError> {
        let file: TrustedFile = toml::from_str(content).map_err(|source| PolicyError {
            code: "CF_POLICY_CONFIG_INVALID",
            message: format!("cannot parse trusted policy {}: {source}", path.display()),
        })?;
        let mut grants = Vec::with_capacity(file.grant.len());
        for entry in file.grant {
            let mut levels = BTreeSet::new();
            for label in &entry.levels {
                let Some(level) = PermissionLevel::parse(label) else {
                    return Err(PolicyError {
                        code: "CF_POLICY_CONFIG_INVALID",
                        message: format!(
                            "unknown permission level {label:?} in trusted policy {}",
                            path.display()
                        ),
                    });
                };
                levels.insert(level);
            }
            if levels.contains(&PermissionLevel::Execute) && entry.programs.is_empty() {
                return Err(PolicyError {
                    code: "CF_POLICY_CONFIG_INVALID",
                    message: format!(
                        "trusted policy {} grants execute without naming programs; list the \
                         programs or use [\"*\"] deliberately",
                        path.display()
                    ),
                });
            }
            let workspaces: Vec<PathBuf> = entry
                .workspace
                .iter()
                .map(PathBuf::from)
                .chain(entry.workspaces.iter().map(PathBuf::from))
                .collect();
            grants.push(Grant {
                source: GrantSource::TrustedFile(path.to_path_buf()),
                workspaces: workspaces
                    .iter()
                    .map(|workspace| canonical_root(workspace))
                    .collect(),
                levels,
                programs: entry.programs.iter().cloned().collect(),
            });
        }
        Ok(Self { grants })
    }

    pub fn grants(&self) -> &[Grant] {
        &self.grants
    }

    pub fn is_empty(&self) -> bool {
        self.grants.is_empty()
    }

    /// Grants that apply to `root`, keyed for reuse within one decision.
    fn matching(&self, root: &Path) -> Vec<&Grant> {
        self.grants
            .iter()
            .filter(|grant| grant.applies_to(root))
            .collect()
    }

    fn opening(&self, root: &Path, level: PermissionLevel) -> Vec<&Grant> {
        self.matching(root)
            .into_iter()
            .filter(|grant| grant.levels.contains(&level))
            .collect()
    }

    /// Programs the host authorized for `level` in `root`, ignoring grants that
    /// do not open that level.
    ///
    /// A grant naming only `Execute` leaves an `Analyze`-level question with
    /// `ProgramScope::None` ("no statement"), so read-only enrichment stays
    /// available; a grant that states programs for the asked level binds it.
    pub fn program_scope(&self, root: &Path, level: PermissionLevel) -> ProgramScope {
        let mut scope = ProgramScope::None;
        for grant in self.opening(root, level) {
            scope.absorb(grant.programs());
        }
        scope
    }

    pub fn sources_for(&self, root: &Path, level: PermissionLevel) -> Vec<String> {
        self.opening(root, level)
            .into_iter()
            .map(|grant| grant.source.label())
            .collect()
    }
}

/// Resolved outcome of one policy question, kept so callers can log *why* and
/// *who authorized* a side effect instead of only that it was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyDecision {
    pub allowed: bool,
    pub level: PermissionLevel,
    pub program: Option<String>,
    pub reason: DecisionReason,
    pub code: Option<&'static str>,
    pub message: String,
    pub grant_sources: Vec<String>,
    pub program_scope: ProgramScope,
    pub repository_policy_file: Option<PathBuf>,
    /// Levels the repository tried to grant for itself; always ignored.
    pub ignored_self_grants: Vec<&'static str>,
}

/// The audit tail every decision carries, grouped so the constructors stay
/// readable and a caller cannot accidentally drop one field.
struct DecisionContext {
    grant_sources: Vec<String>,
    program_scope: ProgramScope,
    repository_policy_file: Option<PathBuf>,
    ignored_self_grants: Vec<&'static str>,
}

impl DecisionContext {
    fn allow(
        self,
        level: PermissionLevel,
        program: Option<&str>,
        reason: DecisionReason,
    ) -> PolicyDecision {
        PolicyDecision {
            allowed: true,
            level,
            program: program.map(str::to_owned),
            reason,
            code: None,
            message: String::new(),
            grant_sources: self.grant_sources,
            program_scope: self.program_scope,
            repository_policy_file: self.repository_policy_file,
            ignored_self_grants: self.ignored_self_grants,
        }
    }

    fn deny(
        self,
        level: PermissionLevel,
        program: Option<&str>,
        reason: DecisionReason,
        code: &'static str,
        message: String,
    ) -> PolicyDecision {
        PolicyDecision {
            allowed: false,
            level,
            program: program.map(str::to_owned),
            reason,
            code: Some(code),
            message,
            grant_sources: self.grant_sources,
            program_scope: self.program_scope,
            repository_policy_file: self.repository_policy_file,
            ignored_self_grants: self.ignored_self_grants,
        }
    }
}

impl PolicyDecision {
    /// The refusal as an error, or `None` when the decision allowed the action.
    pub fn error(&self) -> Option<PolicyError> {
        (!self.allowed).then(|| PolicyError {
            code: self.code.unwrap_or("CF_POLICY_DENIED"),
            message: self.message.clone(),
        })
    }

    /// JSON view for evidence bundles and tool envelopes.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "level": self.level.label(),
            "program": self.program,
            "allowed": self.allowed,
            "reason": self.reason.as_str(),
            "code": self.code,
            "grant_sources": self.grant_sources,
            "program_scope": self.program_scope.describe(),
            "repository_policy_file": self
                .repository_policy_file
                .as_ref()
                .map(|path| path.display().to_string()),
            "ignored_self_grants": self.ignored_self_grants,
        })
    }
}

/// Repository-side restrictions. Read-only as an authority source: whatever it
/// says about *allowing* is ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct RepoPermissions {
    read: Option<bool>,
    analyze: Option<bool>,
    prepare: Option<bool>,
    write: Option<bool>,
    execute: Option<bool>,
    publish: Option<bool>,
}

impl RepoPermissions {
    fn statement(&self, level: PermissionLevel) -> Option<bool> {
        match level {
            PermissionLevel::Read => self.read,
            PermissionLevel::Analyze => self.analyze,
            PermissionLevel::Prepare => self.prepare,
            PermissionLevel::Write => self.write,
            PermissionLevel::Execute => self.execute,
            PermissionLevel::Publish => self.publish,
        }
    }

    fn as_options(&self) -> [(&'static str, Option<bool>); 6] {
        [
            ("read", self.read),
            ("analyze", self.analyze),
            ("prepare", self.prepare),
            ("write", self.write),
            ("execute", self.execute),
            ("publish", self.publish),
        ]
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct RepoPolicyFile {
    permissions: RepoPermissions,
    allowed_programs: Vec<String>,
}

/// A workspace's own `.codeforge/policy.toml`, read as a restriction only.
///
/// The only route to one that carries statements is [`RepositoryPolicy::load`]
/// (`Default` gives the absent policy, which refuses nothing); no field is public,
/// nothing deserializes from a caller's document, and every question this type
/// answers can only produce a refusal. An embedding host that executes a *copy* of
/// a workspace (a fleet sandbox, an `optimize` candidate tree) loads the policy
/// from the source workspace and passes it down, because the copy does not carry
/// `.codeforge` (ADR-0017 decision 1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepositoryPolicy {
    file: RepoPolicyFile,
    path: PathBuf,
    present: bool,
}

impl RepositoryPolicy {
    /// Reads `<root>/.codeforge/policy.toml`. A missing or unparsable file yields
    /// an absent policy, which refuses nothing — the same footing as before this
    /// type existed (ADR-0017 decision 5).
    pub fn load(root: &Path) -> Self {
        let path = root.join(".codeforge").join("policy.toml");
        let parsed = std::fs::read_to_string(&path)
            .ok()
            .and_then(|content| toml::from_str::<RepoPolicyFile>(&content).ok());
        match parsed {
            Some(file) => Self {
                file,
                path,
                present: true,
            },
            None => Self {
                file: RepoPolicyFile::default(),
                path,
                present: false,
            },
        }
    }

    fn denies(&self, level: PermissionLevel) -> bool {
        self.present && self.file.permissions.statement(level) == Some(false)
    }

    fn ignored_self_grants(&self) -> Vec<&'static str> {
        if !self.present {
            return Vec::new();
        }
        self.file
            .permissions
            .as_options()
            .into_iter()
            .filter(|(label, statement)| {
                *statement == Some(true)
                    && PermissionLevel::parse(label).is_some_and(PermissionLevel::needs_grant)
            })
            .map(|(label, _)| label)
            .collect()
    }

    /// The repository may only narrow the trusted program set; an empty list is
    /// "no statement", not "deny everything". Entries name programs under
    /// [`program_matches_designation`] rather than [`same_program`]: a bare entry
    /// states which tool the repository expects, so it also covers the resolved
    /// path the engine actually spawns, while an absolute entry still means that
    /// one executable (ADR-0017 decision 3). Widening here cannot widen the host
    /// boundary, because the trusted grant is consulted first.
    fn narrows(&self, program: &str) -> bool {
        self.present
            && !self.file.allowed_programs.is_empty()
            && !self
                .file
                .allowed_programs
                .iter()
                .any(|candidate| program_matches_designation(candidate, program))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustedGrant {
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    workspaces: Vec<String>,
    #[serde(default)]
    levels: Vec<String>,
    #[serde(default)]
    programs: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrustedFile {
    #[serde(default)]
    grant: Vec<TrustedGrant>,
}

#[derive(Debug, Clone)]
pub struct PolicyEngine {
    authorization: Authorization,
}

impl Default for PolicyEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl PolicyEngine {
    /// Snapshots the ambient host authorization for this process.
    pub fn new() -> Self {
        Self::with_authorization(Authorization::ambient())
    }

    /// Uses an explicitly supplied authorization, which is how tests and the
    /// embedding host avoid depending on process environment.
    pub const fn with_authorization(authorization: Authorization) -> Self {
        Self { authorization }
    }

    pub const fn authorization(&self) -> &Authorization {
        &self.authorization
    }

    pub fn require(
        &self,
        root: &Path,
        level: PermissionLevel,
        program: Option<&str>,
    ) -> Result<(), PolicyError> {
        self.require_with_repository(root, level, program, None)
    }

    /// As [`Self::require`], for an execution that stands in for another
    /// workspace (ADR-0017 decision 1).
    ///
    /// `repository` replaces the file the engine would otherwise read from
    /// `root`, and only that: the trusted grant set and the path boundary are
    /// still resolved against `root`, because `root` is where the process runs.
    /// Passing `None` keeps the default behaviour exactly.
    pub fn require_with_repository(
        &self,
        root: &Path,
        level: PermissionLevel,
        program: Option<&str>,
        repository: Option<&RepositoryPolicy>,
    ) -> Result<(), PolicyError> {
        let decision = self.explain_with_repository(root, level, program, repository);
        if decision.allowed {
            Ok(())
        } else {
            Err(PolicyError {
                code: decision.code.unwrap_or("CF_POLICY_DENIED"),
                message: decision.message,
            })
        }
    }

    /// Full decision including the authorization source and any repository
    /// self-grant attempt, for evidence and diagnostics.
    ///
    /// Order is fixed: a repository denial is reported before an ungranted level,
    /// the level question is answered before any program is named, and only then
    /// does the program allow-list narrow the answer. A `program: None` question
    /// therefore never fails because a list happens to be populated.
    pub fn explain(
        &self,
        root: &Path,
        level: PermissionLevel,
        program: Option<&str>,
    ) -> PolicyDecision {
        self.explain_with_repository(root, level, program, None)
    }

    /// As [`Self::explain`], with the repository policy supplied by the caller.
    ///
    /// `None` reads `<root>/.codeforge/policy.toml`, which is correct whenever the
    /// execution happens in the workspace it belongs to. A sandbox or candidate
    /// copy of a workspace carries no `.codeforge` directory (`codeforge-core`'s
    /// `copy_workspace` excludes it), so the caller names the source workspace's
    /// policy here; otherwise the repository's ceiling would silently stop
    /// applying (ADR-0017 background 2).
    pub fn explain_with_repository(
        &self,
        root: &Path,
        level: PermissionLevel,
        program: Option<&str>,
        repository: Option<&RepositoryPolicy>,
    ) -> PolicyDecision {
        let canonical = canonical_root(root);
        let loaded;
        let repo = match repository {
            Some(policy) => policy,
            None => {
                loaded = RepositoryPolicy::load(&canonical);
                &loaded
            }
        };
        let opening = self.authorization.opening(&canonical, level);
        let context = DecisionContext {
            grant_sources: opening.iter().map(|grant| grant.source.label()).collect(),
            program_scope: self.authorization.program_scope(&canonical, level),
            repository_policy_file: repo.present.then(|| repo.path.clone()),
            ignored_self_grants: repo.ignored_self_grants(),
        };

        if repo.denies(level) {
            return context.deny(
                level,
                program,
                DecisionReason::RepositoryDeniedLevel,
                level_denial_code(level),
                format!(
                    "{} access is denied for this workspace by repository policy {}",
                    level.label(),
                    repo.path.display()
                ),
            );
        }

        if opening.is_empty() && level.needs_grant() {
            return context.deny(
                level,
                program,
                DecisionReason::NotGranted,
                level_denial_code(level),
                format!(
                    "{} (no trusted grant opens {} for {}; repository policy cannot \
                     self-authorize)",
                    hint_for(level),
                    level.label(),
                    canonical.display(),
                ),
            );
        }

        if let Some(program) = program {
            if !context.program_scope.admits(program, level) {
                let scope = context.program_scope.describe().to_owned();
                return context.deny(
                    level,
                    Some(program),
                    DecisionReason::ProgramNotAuthorized,
                    "CF_POLICY_COMMAND_DENIED",
                    format!(
                        "program {program:?} is not on the authorized command allow-list \
                         (scope: {scope})"
                    ),
                );
            }
            if repo.narrows(program) {
                return context.deny(
                    level,
                    Some(program),
                    DecisionReason::ProgramDeniedByRepository,
                    "CF_POLICY_COMMAND_DENIED",
                    format!(
                        "program {program:?} is authorized by the host but excluded by the \
                         repository allow-list in {}",
                        repo.path.display()
                    ),
                );
            }
        }

        let reason = if level.needs_grant() {
            DecisionReason::Granted
        } else {
            DecisionReason::OpenByDefault
        };
        context.allow(level, program, reason)
    }
}

fn level_denial_code(level: PermissionLevel) -> &'static str {
    match level {
        PermissionLevel::Publish => "CF_POLICY_PUBLISH_DENIED",
        _ => "CF_POLICY_DENIED",
    }
}

fn hint_for(level: PermissionLevel) -> &'static str {
    match level {
        PermissionLevel::Write => {
            "grant write from the host session (CODEFORGE_ALLOW_WRITE=1) \
            or a trusted policy file"
        }
        PermissionLevel::Execute => {
            "grant execute from the host session \
            (CODEFORGE_ALLOW_EXECUTE=1 with CODEFORGE_ALLOW_PROGRAMS) or a trusted policy file"
        }
        PermissionLevel::Publish => {
            "grant publish separately (CODEFORGE_ALLOW_PUBLISH=1); it is \
            never implied by write or execute"
        }
        _ => "this level is open by default",
    }
}

fn canonical_root(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| normalize_fallback(path))
}

/// Used when the path does not exist yet, so a grant can still be bound to it.
fn normalize_fallback(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Canonicalizes as much of `path` as the filesystem can resolve, re-attaching
/// the components that do not exist yet.
///
/// `canonical_root` gives up on an absent path and keeps its raw spelling, which
/// can differ from the canonical form of the same directory: `%TEMP%` may carry
/// a short name while `canonicalize` reports the long one. Comparing those two
/// spellings component-wise reports a document inside the workspace as outside
/// it, which would hand the grant authority over the repository it sits in.
/// Walking up to the deepest resolvable ancestor keeps both sides in one
/// spelling; if nothing resolves, the raw lexical form is returned.
fn canonical_document_path(path: &Path) -> PathBuf {
    let mut ancestor = path.to_path_buf();
    let mut trailing: Vec<PathBuf> = Vec::new();
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name() else {
            return normalize_fallback(path);
        };
        trailing.push(PathBuf::from(name));
        if !ancestor.pop() {
            return normalize_fallback(path);
        }
    }
    let Ok(canonical) = std::fs::canonicalize(&ancestor) else {
        return normalize_fallback(path);
    };
    let mut out = canonical;
    for name in trailing.iter().rev() {
        out.push(name);
    }
    out
}

fn conflicting_host_namespaces(present: impl Fn(&str) -> bool) -> bool {
    let used = |prefix: &str| {
        [
            "ALLOW_WRITE",
            "ALLOW_EXECUTE",
            "ALLOW_PUBLISH",
            "ALLOW_PROGRAMS",
            "GRANT_WORKSPACES",
            "POLICY_FILE",
        ]
        .iter()
        .any(|suffix| present(&format!("{prefix}_{suffix}")))
    };
    used("CODEFORGE") && used("ERGONDESU")
}

fn host_setting(legacy: &str) -> Result<String, std::env::VarError> {
    let key = legacy.replacen("CODEFORGE_", "ERGONDESU_", 1);
    match std::env::var(key) {
        Err(std::env::VarError::NotPresent) => std::env::var(legacy),
        value => value,
    }
}

fn trusted_config_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(explicit) = host_setting("CODEFORGE_POLICY_FILE")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    {
        paths.push(PathBuf::from(explicit));
    }
    if let Some(dir) = platform_config_dir() {
        paths.push(dir.join("codeforge").join("policy.toml"));
    }
    paths.retain(|path| path.is_file());
    paths
}

fn platform_config_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(appdata) = non_empty_env("APPDATA") {
            return Some(PathBuf::from(appdata));
        }
        non_empty_env("USERPROFILE")
            .map(|profile| PathBuf::from(profile).join("AppData").join("Roaming"))
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = non_empty_env("XDG_CONFIG_HOME") {
            return Some(PathBuf::from(xdg));
        }
        non_empty_env("HOME").map(|home| PathBuf::from(home).join(".config"))
    }
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

#[test]
fn mixed_host_grants_fail_closed() {
    assert!(conflicting_host_namespaces(|name| matches!(
        name,
        "ERGONDESU_ALLOW_EXECUTE" | "CODEFORGE_GRANT_WORKSPACES"
    )));
    assert!(!conflicting_host_namespaces(|name| matches!(
        name,
        "ERGONDESU_RUST_ANALYZER" | "CODEFORGE_ALLOW_WRITE"
    )));
}

fn session_grant_from_env() -> Option<Grant> {
    let mut levels = BTreeSet::new();
    if env_flag("CODEFORGE_ALLOW_WRITE") {
        levels.insert(PermissionLevel::Write);
    }
    if env_flag("CODEFORGE_ALLOW_EXECUTE") {
        levels.insert(PermissionLevel::Execute);
    }
    if env_flag("CODEFORGE_ALLOW_PUBLISH") {
        levels.insert(PermissionLevel::Publish);
    }
    if levels.is_empty() {
        return None;
    }
    let mut programs = env_set("CODEFORGE_ALLOW_PROGRAMS");
    if levels.contains(&PermissionLevel::Execute) && programs.is_empty() {
        // Backwards-compatible session default: an execute grant with no stated
        // program list authorizes any program, exactly as before.
        programs.insert(ANY_PROGRAM.to_owned());
    }
    // Stored in canonical form like every other grant source: `canonicalize`
    // yields a `\\?\` verbatim prefix on Windows and `path_within` treats a plain
    // spelling as outside that boundary, so a raw path would authorize nothing.
    let workspaces: Vec<PathBuf> = env_set("CODEFORGE_GRANT_WORKSPACES")
        .into_iter()
        .map(|workspace| canonical_root(Path::new(&workspace)))
        .collect();
    Some(Grant {
        source: GrantSource::SessionEnv,
        workspaces,
        levels,
        programs,
    })
}

fn env_flag(name: &str) -> bool {
    host_setting(name).is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        )
    })
}

fn env_set(name: &str) -> BTreeSet<String> {
    host_setting(name)
        .ok()
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine_for(root: &Path, levels: &[PermissionLevel], programs: &[&str]) -> PolicyEngine {
        PolicyEngine::with_authorization(Authorization::for_workspace(
            GrantSource::HostSession,
            root,
            levels.iter().copied(),
            programs.iter().map(|program| (*program).to_owned()),
        ))
    }

    fn repo_policy(root: &Path, body: &str) {
        std::fs::create_dir_all(root.join(".codeforge")).expect("mkdir");
        std::fs::write(root.join(".codeforge").join("policy.toml"), body).expect("policy");
    }

    /// Criterion A-1: repository content cannot raise its own ceiling.
    #[test]
    fn repository_policy_cannot_self_authorize() {
        let dir = tempfile::tempdir().expect("tempdir");
        repo_policy(
            dir.path(),
            "[permissions]\nwrite = true\nexecute = true\npublish = true\n\
             allowed_programs = [\"cargo\"]\n",
        );
        let engine = PolicyEngine::with_authorization(Authorization::empty());
        for level in [
            PermissionLevel::Write,
            PermissionLevel::Execute,
            PermissionLevel::Publish,
        ] {
            let decision = engine.explain(dir.path(), level, None);
            assert!(
                !decision.allowed,
                "repository self-grant must not open {}",
                level.label()
            );
            assert_eq!(decision.reason, DecisionReason::NotGranted);
        }
        let expected = ["execute", "publish", "write"];
        for label in expected {
            assert!(
                engine
                    .explain(dir.path(), PermissionLevel::Read, None)
                    .ignored_self_grants
                    .contains(&label),
                "attempted self-grant {label:?} must be reported for evidence"
            );
        }
        assert!(
            engine
                .explain(dir.path(), PermissionLevel::Read, None)
                .allowed,
            "reads stay open and are not blocked by an unrelated self-grant"
        );
    }

    /// Criterion A-2: a correctly scoped trusted grant does open the flow, and the
    /// source is recorded so evidence can name who authorized it.
    #[test]
    fn trusted_grant_opens_write_and_records_source() {
        let dir = tempfile::tempdir().expect("tempdir");
        let engine = engine_for(dir.path(), &[PermissionLevel::Write], &[]);
        let decision = engine.explain(dir.path(), PermissionLevel::Write, None);
        assert!(decision.allowed, "{}", decision.message);
        assert_eq!(decision.reason, DecisionReason::Granted);
        assert_eq!(decision.grant_sources, vec!["host-session-api".to_owned()]);
        assert!(
            !engine
                .explain(dir.path(), PermissionLevel::Publish, None)
                .allowed,
            "write must never imply publish"
        );
        assert_eq!(
            engine
                .explain(dir.path(), PermissionLevel::Publish, None)
                .code,
            Some("CF_POLICY_PUBLISH_DENIED")
        );
    }

    /// Criterion A-3 plus the generic/specific fix: a non-empty program list must
    /// not reject the generic `program: None` gate, and only named programs are
    /// filtered against the list.
    #[test]
    fn generic_execute_gate_is_not_rejected_by_the_program_list() {
        let dir = tempfile::tempdir().expect("tempdir");
        let engine = engine_for(dir.path(), &[PermissionLevel::Execute], &["cargo"]);
        engine
            .require(dir.path(), PermissionLevel::Execute, None)
            .expect("generic execute gate must pass under a non-empty allow-list");
        engine
            .require(dir.path(), PermissionLevel::Execute, Some("cargo"))
            .expect("allow-listed program runs");
        let denied = engine
            .require(dir.path(), PermissionLevel::Execute, Some("curl"))
            .expect_err("off-list program is refused");
        assert_eq!(denied.code, "CF_POLICY_COMMAND_DENIED");
        let decision = engine.explain(dir.path(), PermissionLevel::Execute, Some("curl"));
        assert_eq!(decision.reason, DecisionReason::ProgramNotAuthorized);
        assert_eq!(
            decision.program_scope,
            ProgramScope::Listed(["cargo".to_owned()].into_iter().collect())
        );
    }

    #[test]
    fn execute_without_a_trusted_grant_denies_by_level_not_by_list() {
        let dir = tempfile::tempdir().expect("tempdir");
        let engine = PolicyEngine::with_authorization(Authorization::empty());
        for program in [None, Some("cargo")] {
            let decision = engine.explain(dir.path(), PermissionLevel::Execute, program);
            assert!(!decision.allowed);
            assert_eq!(decision.reason, DecisionReason::NotGranted);
            assert_eq!(decision.code, Some("CF_POLICY_DENIED"));
        }
    }

    /// Criterion A-4: a grant bound to one workspace cannot be reused elsewhere.
    #[test]
    fn grant_is_bound_to_its_workspace() {
        let granted = tempfile::tempdir().expect("granted tempdir");
        let other = tempfile::tempdir().expect("other tempdir");
        let engine = engine_for(
            granted.path(),
            &[PermissionLevel::Write, PermissionLevel::Execute],
            &["cargo"],
        );
        assert!(
            engine
                .explain(granted.path(), PermissionLevel::Write, None)
                .allowed
        );
        let leaked = engine.explain(other.path(), PermissionLevel::Write, None);
        assert!(
            !leaked.allowed,
            "grant must not follow the caller elsewhere"
        );
        assert_eq!(leaked.reason, DecisionReason::NotGranted);
        assert!(
            !engine
                .explain(other.path(), PermissionLevel::Execute, Some("cargo"))
                .allowed,
            "execute must not leak either"
        );
    }

    /// Criterion A-5 companion: the repository may only tighten.
    #[test]
    fn repository_policy_only_restricts() {
        let dir = tempfile::tempdir().expect("tempdir");
        repo_policy(dir.path(), "[permissions]\nwrite = false\n");
        let engine = engine_for(
            dir.path(),
            &[PermissionLevel::Write, PermissionLevel::Execute],
            &["cargo"],
        );
        let decision = engine.explain(dir.path(), PermissionLevel::Write, None);
        assert!(!decision.allowed);
        assert_eq!(decision.reason, DecisionReason::RepositoryDeniedLevel);
        assert_eq!(decision.code, Some("CF_POLICY_DENIED"));
        assert!(
            engine
                .explain(dir.path(), PermissionLevel::Execute, None)
                .allowed,
            "a repository denial of write must not reach unrelated levels"
        );

        let narrowed = tempfile::tempdir().expect("narrowed tempdir");
        repo_policy(narrowed.path(), "allowed_programs = [\"cargo\"]\n");
        let engine = engine_for(narrowed.path(), &[PermissionLevel::Execute], &["*"]);
        engine
            .require(narrowed.path(), PermissionLevel::Execute, Some("cargo"))
            .expect("host-trusted and repository-listed");
        let decision = engine.explain(narrowed.path(), PermissionLevel::Execute, Some("sh"));
        assert!(!decision.allowed);
        assert_eq!(
            decision.reason,
            DecisionReason::ProgramDeniedByRepository,
            "a wildcard host grant must still obey the repository narrowing"
        );
        assert_eq!(decision.program_scope, ProgramScope::Any);
    }

    /// The repository narrowing speaks the same designation language as the host
    /// grant: one entry covers one executable's spellings, and a bare entry never
    /// stands in for a resolved path (or the reverse).
    #[test]
    fn repository_narrowing_follows_one_executable_across_spellings() {
        let (listed, variant, unrelated) = if cfg!(windows) {
            (
                r"D:\apps\tools\cargo\bin\cargo.exe",
                r"\\?\D:\apps\tools\cargo\bin\CARGO",
                r"D:\other\cargo.exe",
            )
        } else {
            ("/usr/bin/cargo", "/usr/bin/./cargo", "/opt/cargo")
        };
        let dir = tempfile::tempdir().expect("tempdir");
        repo_policy(dir.path(), &format!("allowed_programs = ['{listed}']\n"));
        let engine = engine_for(dir.path(), &[PermissionLevel::Execute], &["*"]);
        engine
            .require(dir.path(), PermissionLevel::Execute, Some(variant))
            .expect("the repository lists that same executable");
        for program in [unrelated, "cargo"] {
            let decision = engine.explain(dir.path(), PermissionLevel::Execute, Some(program));
            assert!(
                !decision.allowed,
                "{program} is a different designation than the listed {listed}"
            );
            assert_eq!(
                decision.reason,
                DecisionReason::ProgramDeniedByRepository,
                "the host grant is wide, so only the repository narrowing can refuse {program}"
            );
        }
    }

    /// A repository names a **tool**; the engine spawns whatever that tool resolves
    /// to. A bare entry has to cover the resolved path, otherwise the honest author
    /// who writes `allowed_programs = ["cargo"]` locks their own verification out
    /// and only a checked-in host filesystem layout passes (ADR-0017 background 5).
    #[test]
    fn bare_repository_entry_covers_the_resolved_program() {
        let (listed, other_listed, unlisted) = if cfg!(windows) {
            (
                r"D:\apps\tools\cargo\bin\cargo.exe",
                r"D:\apps\tools\cargo\bin\rustfmt.exe",
                r"D:\apps\tools\git\bin\git.exe",
            )
        } else {
            (
                "/usr/local/bin/cargo",
                "/usr/local/bin/rustfmt",
                "/usr/local/bin/git",
            )
        };
        let dir = tempfile::tempdir().expect("tempdir");
        repo_policy(dir.path(), "allowed_programs = [\"cargo\", \"rustfmt\"]\n");
        let engine = engine_for(dir.path(), &[PermissionLevel::Execute], &["*"]);
        for program in [listed, other_listed] {
            engine
                .require(dir.path(), PermissionLevel::Execute, Some(program))
                .unwrap_or_else(|error| {
                    panic!("{program} is the tool the repository listed: {error}")
                });
        }
        for program in [unlisted, "git"] {
            let decision = engine.explain(dir.path(), PermissionLevel::Execute, Some(program));
            assert!(
                !decision.allowed,
                "{program} is neither of the two tools the repository listed"
            );
            assert_eq!(
                decision.reason,
                DecisionReason::ProgramDeniedByRepository,
                "the wide host grant proves the refusal came from the repository list"
            );
        }
    }

    /// The hand-down exists because a sandbox copy carries no `.codeforge`: left to
    /// the copy, the engine reports "no repository policy" and the ceiling lapses
    /// exactly while a tree is being mutated on the repository's behalf
    /// (ADR-0017 background 2).
    #[test]
    fn inherited_repository_policy_narrows_a_sandbox_root() {
        let source = tempfile::tempdir().expect("source tempdir");
        let sandbox = tempfile::tempdir().expect("sandbox tempdir");
        let outside = if cfg!(windows) {
            r"D:\apps\tools\cargo\bin\cargo.exe"
        } else {
            "/usr/local/bin/cargo"
        };
        repo_policy(source.path(), "allowed_programs = [\"sh\"]\n");
        let policy = RepositoryPolicy::load(source.path());
        let engine = engine_for(sandbox.path(), &[PermissionLevel::Execute], &["*"]);
        let alone = engine.explain(sandbox.path(), PermissionLevel::Execute, Some(outside));
        assert!(
            alone.allowed && alone.repository_policy_file.is_none(),
            "the copy really does declare no policy, which is the defect"
        );
        let inherited = engine.explain_with_repository(
            sandbox.path(),
            PermissionLevel::Execute,
            Some(outside),
            Some(&policy),
        );
        assert!(!inherited.allowed, "the source repository listed only sh");
        assert_eq!(
            inherited.reason,
            DecisionReason::ProgramDeniedByRepository,
            "a widened reason would mean the host grant took the refusal"
        );
        assert_eq!(
            inherited.repository_policy_file.as_deref(),
            Some(
                source
                    .path()
                    .join(".codeforge")
                    .join("policy.toml")
                    .as_path()
            ),
            "evidence names the repository the ceiling came from, not the copy"
        );
    }

    /// The same lapse covers the level question, not just the program list, so the
    /// inheritance has to answer it too.
    #[test]
    fn inherited_repository_policy_denies_a_level_at_an_unrelated_root() {
        let source = tempfile::tempdir().expect("source tempdir");
        let sandbox = tempfile::tempdir().expect("sandbox tempdir");
        repo_policy(
            source.path(),
            "[permissions]\nwrite = false\nexecute = false\n",
        );
        let policy = RepositoryPolicy::load(source.path());
        let engine = engine_for(
            sandbox.path(),
            &[PermissionLevel::Write, PermissionLevel::Execute],
            &["*"],
        );
        engine
            .require(sandbox.path(), PermissionLevel::Write, None)
            .expect("the copy declares nothing");
        let denied = engine
            .require_with_repository(sandbox.path(), PermissionLevel::Write, None, Some(&policy))
            .expect_err("the source repository denies write");
        assert_eq!(denied.code, "CF_POLICY_DENIED");
        let decision = engine.explain_with_repository(
            sandbox.path(),
            PermissionLevel::Execute,
            None,
            Some(&policy),
        );
        assert!(!decision.allowed);
        assert_eq!(decision.reason, DecisionReason::RepositoryDeniedLevel);
    }

    /// Inheritance moves the repository question only. A program the host never
    /// authorized is still refused **by the host**, so a checked-in list cannot
    /// borrow authority for a tool the operator did not grant (ADR-0006).
    #[test]
    fn inherited_repository_policy_never_widens_the_host_grant() {
        let source = tempfile::tempdir().expect("source tempdir");
        let sandbox = tempfile::tempdir().expect("sandbox tempdir");
        let cargo = if cfg!(windows) {
            r"D:\apps\tools\cargo\bin\cargo.exe"
        } else {
            "/usr/local/bin/cargo"
        };
        repo_policy(source.path(), "allowed_programs = [\"cargo\"]\n");
        let policy = RepositoryPolicy::load(source.path());
        let engine = engine_for(sandbox.path(), &[PermissionLevel::Execute], &["rustfmt"]);
        let decision = engine.explain_with_repository(
            sandbox.path(),
            PermissionLevel::Execute,
            Some(cargo),
            Some(&policy),
        );
        assert!(!decision.allowed);
        assert_eq!(
            decision.reason,
            DecisionReason::ProgramNotAuthorized,
            "the repository listing a tool must not stand in for a host grant"
        );
    }

    /// A trusted document lives **outside** the workspace it authorizes; the grant
    /// binds to that one workspace, opens only the listed levels and programs, and
    /// names its source for evidence.
    #[test]
    fn trusted_document_binds_workspaces_levels_and_programs() {
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let host = tempfile::tempdir().expect("host tempdir");
        let body = format!(
            "[[grant]]\nworkspace = '{}'\nlevels = [\"write\", \"execute\"]\n\
             programs = [\"cargo\", \"git\"]\n",
            workspace.path().to_string_lossy()
        );
        let path = host.path().join("trusted.toml");
        let authorization = Authorization::from_trusted_toml(&body, &path).expect("parse");
        assert_eq!(authorization.grants().len(), 1);
        let grant = &authorization.grants()[0];
        assert_eq!(grant.source, GrantSource::TrustedFile(path.clone()));
        assert_eq!(grant.levels().len(), 2);
        assert!(grant.programs().contains("git"));
        let engine = PolicyEngine::with_authorization(authorization);
        engine
            .require(workspace.path(), PermissionLevel::Execute, Some("git"))
            .expect("listed program");
        assert_eq!(
            engine
                .require(workspace.path(), PermissionLevel::Execute, Some("curl"))
                .expect_err("unlisted")
                .code,
            "CF_POLICY_COMMAND_DENIED"
        );
        assert_eq!(
            engine
                .explain(workspace.path(), PermissionLevel::Execute, None)
                .grant_sources,
            vec![format!("trusted-file:{}", path.display())]
        );
    }

    /// A document inside the workspace it authorizes carries no authority even
    /// when `canonicalize` cannot resolve it. A deleted document, or one under a
    /// parent that was never created, falls back to a plain spelling that the
    /// strict comparison places outside the canonicalized root — which would hand
    /// the grant authority over the very repository the document sits in.
    #[test]
    fn unresolvable_document_inside_the_workspace_carries_no_authority() {
        let workspace = tempfile::tempdir().expect("workspace tempdir");
        let path = workspace.path().join("nested").join("trusted.toml");
        let body = format!(
            "[[grant]]\nworkspace = '{}'\nlevels = [\"write\", \"execute\"]\n\
             programs = [\"cargo\", \"git\"]\n",
            workspace.path().to_string_lossy()
        );
        let authorization = Authorization::from_trusted_toml(&body, &path).expect("parse");
        assert_eq!(authorization.grants().len(), 1);
        let engine = PolicyEngine::with_authorization(authorization);
        for level in [PermissionLevel::Write, PermissionLevel::Execute] {
            for program in [None, Some("git"), Some("cargo")] {
                let decision = engine.explain(workspace.path(), level, program);
                assert!(
                    !decision.allowed,
                    "a document inside the workspace must not authorize {} (program={program:?}); \
                     root={} document={}",
                    level.label(),
                    canonical_root(workspace.path()).display(),
                    canonical_document_path(&path).display()
                );
                assert_eq!(decision.reason, DecisionReason::NotGranted);
            }
        }
    }

    /// An absent document still has to carry the canonical spelling of the
    /// directory it names. `%TEMP%` can hold a short name while `canonicalize`
    /// reports the long one, and those are not the same component sequence —
    /// comparing them is what made an in-workspace document look external.
    #[test]
    fn document_path_resolves_to_the_canonical_spelling_of_its_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("nested").join("trusted.toml");
        assert!(
            !missing.exists(),
            "the fixture must exercise the absent path"
        );
        assert_eq!(
            canonical_document_path(&missing),
            canonical_root(dir.path())
                .join("nested")
                .join("trusted.toml")
        );
        let present = dir.path().join("trusted.toml");
        std::fs::write(&present, b"[[grant]]\n").expect("write document");
        assert_eq!(canonical_document_path(&present), canonical_root(&present));
    }

    #[test]
    fn malformed_trusted_documents_fail_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("outside.toml");
        let unknown_level = format!(
            "[[grant]]\nworkspace = '{}'\nlevels = [\"write\", \"superuser\"]\n",
            dir.path().to_string_lossy()
        );
        assert_eq!(
            Authorization::from_trusted_toml(&unknown_level, &path)
                .expect_err("unknown level")
                .code,
            "CF_POLICY_CONFIG_INVALID"
        );
        let unknown_key = format!(
            "[[grant]]\nworkspace = '{}'\nlevels = [\"write\"]\nadmin = true\n",
            dir.path().to_string_lossy()
        );
        assert!(
            Authorization::from_trusted_toml(&unknown_key, &path).is_err(),
            "a typo must not silently change the grant set"
        );
        let unlisted_execute = format!(
            "[[grant]]\nworkspace = '{}'\nlevels = [\"execute\"]\n",
            dir.path().to_string_lossy()
        );
        assert_eq!(
            Authorization::from_trusted_toml(&unlisted_execute, &path)
                .expect_err("execute must name its programs")
                .code,
            "CF_POLICY_CONFIG_INVALID",
            "an execute grant with no program list must not be accepted as unbounded"
        );
    }

    #[test]
    fn policy_file_inside_the_repository_carries_no_authority() {
        let dir = tempfile::tempdir().expect("tempdir");
        let planted = dir.path().join(".codeforge").join("host.toml");
        std::fs::create_dir_all(dir.path().join(".codeforge")).expect("mkdir");
        std::fs::write(&planted, "").expect("write");
        let authorization = Authorization::with_grants([Grant::new(
            GrantSource::TrustedFile(planted),
            [],
            [PermissionLevel::Write],
            std::iter::empty::<&str>(),
        )]);
        let engine = PolicyEngine::with_authorization(authorization);
        let decision = engine.explain(dir.path(), PermissionLevel::Write, None);
        assert!(
            !decision.allowed,
            "a grant file shipped inside the workspace is repository content"
        );
        assert_eq!(decision.reason, DecisionReason::NotGranted);
    }

    #[test]
    fn program_scope_unions_across_grants() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = Grant::new(
            GrantSource::HostSession,
            [dir.path().to_path_buf()],
            [PermissionLevel::Execute],
            ["cargo".to_owned()],
        );
        let second = Grant::new(
            GrantSource::SessionEnv,
            [dir.path().to_path_buf()],
            [PermissionLevel::Execute],
            ["git".to_owned()],
        );
        let authorization = Authorization::with_grants([first, second]);
        let engine = PolicyEngine::with_authorization(authorization.clone());
        for program in ["cargo", "git"] {
            engine
                .require(dir.path(), PermissionLevel::Execute, Some(program))
                .expect("union of both grants");
        }
        assert!(
            !engine
                .explain(dir.path(), PermissionLevel::Execute, Some("curl"))
                .allowed
        );
        assert_eq!(
            authorization
                .program_scope(
                    &canonical_root(Path::new("/definitely/not/granted")),
                    PermissionLevel::Execute
                )
                .describe(),
            "none"
        );
    }

    /// The allow-list binds the level that states it. A host that only grants
    /// `Execute` for `cargo` must still get read-only enrichment (an `Analyze`
    /// question, which is open by default), but a host that names programs for
    /// `Analyze` narrows which analyzers may spawn.
    #[test]
    fn program_list_is_level_scoped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let execute_only = Grant::new(
            GrantSource::HostSession,
            [dir.path().to_path_buf()],
            [PermissionLevel::Execute],
            ["cargo".to_owned()],
        );
        let engine = PolicyEngine::with_authorization(Authorization::with_grants([execute_only]));
        engine
            .require(dir.path(), PermissionLevel::Analyze, Some("ruff"))
            .expect("an Execute-only list does not bind the Analyze level");

        let analyzers = Grant::new(
            GrantSource::HostSession,
            [dir.path().to_path_buf()],
            [PermissionLevel::Analyze],
            ["clippy".to_owned()],
        );
        let engine = PolicyEngine::with_authorization(Authorization::with_grants([analyzers]));
        engine
            .require(dir.path(), PermissionLevel::Analyze, Some("clippy"))
            .expect("listed analyzer");
        let error = engine
            .require(dir.path(), PermissionLevel::Analyze, Some("ruff"))
            .expect_err("unlisted analyzer");
        assert_eq!(error.code, "CF_POLICY_COMMAND_DENIED");
    }

    #[test]
    fn bare_and_absolute_programs_are_different_authorities() {
        let listed = ProgramScope::Listed(["rustfmt".to_owned()].into_iter().collect());
        assert!(listed.admits("rustfmt", PermissionLevel::Execute));
        let resolved = if cfg!(windows) {
            r"D:\apps\tools\cargo\bin\rustfmt.exe"
        } else {
            "/usr/local/bin/rustfmt"
        };
        assert!(
            !listed.admits(resolved, PermissionLevel::Execute),
            "a bare entry authorizes whatever PATH yields, not one resolved file"
        );
    }

    #[test]
    fn listed_program_grant_follows_one_executable_across_spellings() {
        // Fleet and core hand the resolved spelling to Command::new, so a grant
        // written any other way for the same file still has to admit it.
        let (granted, asked, other) = if cfg!(windows) {
            (
                r"D:\apps\tools\cargo\bin\rustfmt.exe",
                r"\\?\D:\apps\tools\cargo\bin\RUSTFMT",
                r"D:\other\rustfmt.exe",
            )
        } else {
            (
                "/usr/local/bin/rustfmt",
                "/usr/local/bin/./rustfmt",
                "/opt/rustfmt",
            )
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let engine = engine_for(dir.path(), &[PermissionLevel::Execute], &[granted]);
        engine
            .require(dir.path(), PermissionLevel::Execute, Some(asked))
            .expect("one executable, another spelling");
        let error = engine
            .require(dir.path(), PermissionLevel::Execute, Some(other))
            .expect_err("a different file stays off the list");
        assert_eq!(error.code, "CF_POLICY_COMMAND_DENIED");
    }
}
