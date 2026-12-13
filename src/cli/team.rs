//! Product-level `ee team` commands over mesh primitives.

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;

use clap::{Parser, Subcommand};
use serde_json::json;

use crate::db::DbConnection;
use crate::mesh::peer_state::MeshDriftThresholds;
use crate::mesh::team::{
    TeamInviteReport, TeamMemberRecord, TeamStatusReport, add_local_team_node, adopt_team_project,
    any_local_team_paused, attest_local_id_token, create_local_team_with_store,
    execute_team_idp_token_poll, execute_team_steward_once, fetch_local_team_body,
    inspect_team_health, inspect_team_port, join_team_with_code_on_store, leave_local_team,
    list_team_activity, list_team_projects, local_team_status, migrate_local_team_port,
    mint_team_invite_with_store, pinned_team_jwks_uri, plan_team_idp_device,
    reconcile_local_team_membership, reconcile_local_team_projects, remove_team_member,
    require_tailnet_attested, resume_pending_invite, revalidate_team_identities,
    revoke_team_invite, revoke_team_invites_before_floor, rotate_local_signing_key,
    serve_one_bootstrap_join_with_store, serve_one_invite_first_sync, set_local_team_paused,
    set_team_oidc_provider, share_team_bodies_represented, share_team_history, share_team_project,
    team_idp_status, unshare_team_bodies,
};
use crate::mesh::team::{TeamJoinFirstSync, TeamJoinSyncFailure};
use crate::models::{DomainError, ProcessExitCode};
use crate::output;

use super::{Cli, write_domain_error, write_stdout};

/// Subcommands for `ee team`.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum TeamCommand {
    /// Create a local team genesis on the origin stream.
    Create(TeamCreateArgs),
    /// Show locally recorded team genesis events.
    Status(TeamStatusArgs),
    /// Mint an invite and serve it in the foreground unless a broker confirms its route.
    Invite(TeamInviteArgs),
    /// Join a team by proving an invite over live TCP.
    Join(TeamJoinArgs),
    /// Revoke a pending invite.
    Revoke(TeamRevokeArgs),
    /// Share origin-owned history as metadata-only origin events.
    #[command(subcommand)]
    Share(TeamShareCommand),
    /// Stop future serving of previously published bodies.
    #[command(subcommand)]
    Unshare(TeamUnshareCommand),
    /// Membership list/remove.
    #[command(subcommand)]
    Members(TeamMembersCommand),
    /// Leave the local team (self removal).
    Leave(TeamLeaveArgs),
    /// Run one mesh sync cycle for the local team.
    Sync(TeamSyncArgs),
    /// Pause team network exchange.
    Pause(TeamPauseArgs),
    /// Resume team network exchange.
    Resume(TeamResumeArgs),
    /// List closed-metadata team activity.
    Activity(TeamActivityArgs),
    /// Mint, adopt, or list team project identities.
    #[command(subcommand)]
    Projects(TeamProjectsCommand),
    /// Fetch a published body from the local hardened cache.
    #[command(subcommand)]
    Fetch(TeamFetchCommand),
    /// Foreground steward pass.
    #[command(subcommand)]
    Steward(TeamStewardCommand),
    /// Read-only team health checks.
    Doctor(TeamDoctorArgs),
    /// Tailnet-attested identity policy.
    #[command(subcommand)]
    Idp(TeamIdpCommand),
    /// Encrypted pair-key and signing-seed backup.
    #[command(subcommand)]
    Credentials(TeamCredentialsCommand),
    /// Inspect or migrate the folded team hello port.
    #[command(subcommand)]
    Port(TeamPortCommand),
}

/// Nested `ee team port` verbs.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum TeamPortCommand {
    /// Show the folded hello port without rewriting genesis.
    Show(TeamPortShowArgs),
    /// Append a versioned `teamPortMigrated` event and rewrite enrolled locators.
    Migrate(TeamPortMigrateArgs),
}

/// Nested `ee team credentials` verbs.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum TeamCredentialsCommand {
    /// Write an encrypted credential backup under the workspace keys tree.
    Backup(TeamCredentialsBackupArgs),
    /// Restore pair keys and signing seeds from an encrypted backup.
    Restore(TeamCredentialsRestoreArgs),
}

/// Nested `ee team fetch` verbs.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum TeamFetchCommand {
    /// Read one published body cache key.
    Body(TeamFetchBodyArgs),
}

/// Nested `ee team steward` verbs.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum TeamStewardCommand {
    /// Plan and, if triggered, run one mesh sync.
    #[command(name = "once", alias = "run-once")]
    RunOnce(TeamStewardRunOnceArgs),
}

/// Nested `ee team projects` verbs.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum TeamProjectsCommand {
    /// Mint a team-scoped project id for a local path.
    Share(TeamProjectsShareArgs),
    /// Map an existing project id onto a local path.
    Adopt(TeamProjectsAdoptArgs),
    /// List minted and adopted projects.
    List(TeamProjectsListArgs),
    /// Replay origin project shares onto local rows.
    Reconcile(TeamProjectsReconcileArgs),
}

/// Nested `ee team members` verbs.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum TeamMembersCommand {
    /// List recorded members.
    List(TeamMembersListArgs),
    /// Remove a non-self member.
    Remove(TeamMembersRemoveArgs),
    /// Bind another local node to the self member.
    AddNode(TeamMembersAddNodeArgs),
    /// Rotate the local signing key.
    RotateKey(TeamMembersRotateKeyArgs),
    /// Replay origin membership events onto local rows.
    Reconcile(TeamMembersReconcileArgs),
    /// Recheck tailnet owners against the recorded IdP policy.
    Revalidate(TeamMembersRevalidateArgs),
}

/// Nested `ee team idp` verbs.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum TeamIdpCommand {
    /// Require every member node to be owned by a tailnet login.
    Require(TeamIdpRequireArgs),
    /// Show the recorded identity policy.
    Status(TeamIdpStatusArgs),
    /// Pin a secretless-public OIDC issuer from a local discovery document.
    Set(TeamIdpSetArgs),
    /// Plan a local RFC 8628 device ceremony from offline JSON.
    Device(TeamIdpDeviceArgs),
    /// Bind allowlisted ID-token claims to the local self member.
    Attest(TeamIdpAttestArgs),
}

/// Nested `ee team share` verbs.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum TeamShareCommand {
    /// Preview or project pre-team local memories.
    History(TeamShareHistoryArgs),
    /// Preview or publish origin-owned bodies into the local cache.
    Bodies(TeamShareBodiesArgs),
}

/// Nested `ee team unshare` verbs.
#[derive(Clone, Debug, Eq, PartialEq, Subcommand)]
pub enum TeamUnshareCommand {
    /// Stop future body serving from this node.
    Bodies(TeamUnshareBodiesArgs),
}

/// Arguments for `ee team create`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamCreateArgs {
    /// Human display name for the team.
    #[arg(long)]
    pub name: String,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team status`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamStatusArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team invite`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamInviteArgs {
    /// Live TCP locator the joiner should contact (IP or IP:port).
    /// When omitted, the local Tailscale IPv4 address is used if present.
    #[arg(long)]
    pub endpoint: Option<String>,

    /// Wait for redemption even if the responder broker owns the listener.
    #[arg(long, conflicts_with = "no_wait")]
    pub wait: bool,

    /// Return immediately only when the broker acknowledges this route.
    #[arg(long, conflicts_with = "resume")]
    pub no_wait: bool,

    /// Lifetime such as 30m or 72h. Defaults to 72h.
    #[arg(long, value_parser = parse_invite_ttl, conflicts_with = "resume")]
    pub ttl: Option<u32>,

    /// Display label only. The invite remains usable by any admitted holder.
    #[arg(long = "for", value_name = "LABEL", conflicts_with = "resume")]
    pub label: Option<String>,

    /// Resume waiting on an existing pending invite without re-emitting the secret.
    #[arg(long, value_name = "INVITE_ID", conflicts_with = "endpoint")]
    pub resume: Option<String>,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team join`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamJoinArgs {
    /// Read a single invite line from stdin. Otherwise prompt on a terminal without echo.
    #[arg(long)]
    pub invite_stdin: bool,

    /// Check the invite and local prerequisites without contacting the inviter.
    #[arg(long)]
    pub dry_run: bool,

    /// Display name the inviter should record for this node.
    #[arg(long, default_value = "joiner")]
    pub name: String,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team revoke`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamRevokeArgs {
    /// Invite id from `ee team invite`.
    #[arg(long, required_unless_present = "all_before_floor")]
    pub invite_id: Option<String>,

    /// Revoke every pending invite created before the authorization floor.
    #[arg(long)]
    pub all_before_floor: bool,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team share bodies`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamShareBodiesArgs {
    /// Publish bearer-approved bodies into the hardened local cache.
    #[arg(long, requires = "token_stdin")]
    pub confirm: bool,

    /// Mint a sensitive `eeap1_` body-approval token on preview.
    #[arg(long, conflicts_with = "confirm")]
    pub issue_token: bool,

    /// Read the body-approval token from bounded stdin. Bearers are never
    /// accepted in process arguments, environment variables, or logs.
    #[arg(long, requires = "confirm")]
    pub token_stdin: bool,

    /// Maximum memories to consider (1–256).
    #[arg(long, default_value_t = 64)]
    pub limit: usize,

    /// Signed body representation. `already_redacted` is allowed; switching an
    /// `exact` publication to `already_redacted` is refused.
    #[arg(long, default_value = "exact")]
    pub representation: String,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team unshare bodies`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamUnshareBodiesArgs {
    /// Confirm the non-erasure unshare.
    #[arg(long)]
    pub confirm: bool,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team share history`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamShareHistoryArgs {
    /// Project the previewed history onto the origin stream.
    #[arg(long)]
    pub confirm: bool,

    /// Maximum memories to consider (1–256).
    #[arg(long, default_value_t = 64)]
    pub limit: usize,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team members list`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamMembersListArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team members remove`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamMembersRemoveArgs {
    /// Member id from `ee team status` / `ee team members list`.
    #[arg(long)]
    pub member_id: String,

    /// Show the complete removal decision without changing the store.
    #[arg(long, conflicts_with = "preview_hash")]
    pub preview: bool,

    /// Apply exactly the reviewed preview. Required for automation.
    #[arg(long, value_name = "HASH")]
    pub preview_hash: Option<String>,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team members add-node`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamMembersAddNodeArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team members rotate-key`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamMembersRotateKeyArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team members reconcile`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamMembersReconcileArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team leave`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamLeaveArgs {
    /// Confirm the irreversible local leave.
    #[arg(long)]
    pub confirm: bool,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team sync`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamSyncArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team pause`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamPauseArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team resume`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamResumeArgs {
    /// Confirm resume after a pause.
    #[arg(long)]
    pub confirm: bool,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team activity`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamActivityArgs {
    /// Exclusive member-attested as-of timestamp (RFC 3339).
    #[arg(long)]
    pub as_of: String,

    /// Restrict to this member display name.
    #[arg(long)]
    pub member: Option<String>,

    /// Restrict to this team project display name.
    #[arg(long)]
    pub project: Option<String>,

    /// Inclusive lower bound. JSON requires RFC 3339. Human mode also
    /// accepts a relative duration such as `2h` or `7d`.
    #[arg(long)]
    pub since: Option<String>,

    /// Resume from an `ee.cursor.v1` token. Invalid/stale tokens yield
    /// an empty page plus `cursorError`.
    #[arg(long)]
    pub cursor: Option<String>,

    /// Maximum events to return (1–1000).
    #[arg(long, default_value_t = 100)]
    pub limit: usize,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team projects share`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamProjectsShareArgs {
    /// Human project name.
    #[arg(long)]
    pub name: String,

    /// Local path this node binds to the project.
    #[arg(long)]
    pub path: String,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team projects adopt`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamProjectsAdoptArgs {
    /// `prj_tm_` project id from another member.
    #[arg(long)]
    pub project_id: String,

    /// Human project name.
    #[arg(long)]
    pub name: String,

    /// Local path this node binds to the project.
    #[arg(long)]
    pub path: String,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team projects list`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamProjectsListArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team projects reconcile`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamProjectsReconcileArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team fetch body`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamFetchBodyArgs {
    /// Body cache key from `ee team share bodies`.
    #[arg(long)]
    pub key: String,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team steward once`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamStewardRunOnceArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team doctor`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamDoctorArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team port show`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamPortShowArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team port migrate`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamPortMigrateArgs {
    /// Next non-privileged hello port. Does not rewrite the genesis event.
    #[arg(long = "to", value_name = "PORT")]
    pub to: u16,

    /// Confirm appending `teamPortMigrated` and rewriting enrolled peer locators.
    #[arg(long)]
    pub confirm: bool,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team credentials backup`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamCredentialsBackupArgs {
    /// Destination file or directory under the workspace. Defaults to
    /// `<workspace>/.ee/keys/mesh-credential-backup/credentials.backup.v1.json`.
    #[arg(long, value_name = "PATH")]
    pub output: Option<PathBuf>,

    /// Read the passphrase from stdin. Never accepted on argv.
    #[arg(long)]
    pub passphrase_stdin: bool,

    /// Replace an existing backup envelope at the destination.
    #[arg(long)]
    pub overwrite: bool,
}

/// Arguments for `ee team credentials restore`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamCredentialsRestoreArgs {
    /// Encrypted backup envelope. May live outside the workspace.
    #[arg(long, value_name = "PATH")]
    pub input: PathBuf,

    /// Read the passphrase from stdin. Never accepted on argv.
    #[arg(long)]
    pub passphrase_stdin: bool,

    /// Replace existing pair-key and signing-seed slots.
    #[arg(long)]
    pub overwrite: bool,
}

/// Arguments for `ee team idp require`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamIdpRequireArgs {
    /// Bind every member node to the tailnet UserProfile owner.
    #[arg(long)]
    pub tailnet_attested: bool,

    /// Optional login domain restriction, e.g. acme.com.
    #[arg(long)]
    pub domain: Option<String>,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team idp status`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamIdpStatusArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team idp set`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamIdpSetArgs {
    /// Issuer URL. Must be https.
    #[arg(long)]
    pub issuer: String,

    /// Public client id. Never a client secret.
    #[arg(long)]
    pub client_id: String,

    /// Local OpenID discovery JSON file. No network is used.
    #[arg(long, value_name = "PATH")]
    pub discovery_json: PathBuf,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team idp device`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamIdpDeviceArgs {
    /// Local OpenID discovery JSON file. No network is used.
    #[arg(long, value_name = "PATH")]
    pub discovery_json: PathBuf,

    /// Local RFC 8628 device-authorization JSON file.
    #[arg(long, value_name = "PATH")]
    pub authorization_json: PathBuf,

    /// Absolute curl binary. Defaults to /usr/bin/curl.
    #[arg(long, value_name = "PATH", default_value = "/usr/bin/curl")]
    pub curl: PathBuf,

    /// Run one constrained HTTPS token poll. Raw tokens are not printed.
    #[arg(long)]
    pub execute: bool,

    /// Absolute CA bundle used to pin TLS for `--execute`. Never `--insecure`.
    #[arg(long, value_name = "PATH")]
    pub ca_bundle: Option<PathBuf>,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team idp attest`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamIdpAttestArgs {
    /// Read the compact ID token from stdin. The only accepted value is `-`;
    /// bearer material is never accepted in process arguments.
    #[arg(long, value_name = "-", value_parser = parse_stdin_sentinel)]
    pub id_token: String,

    /// Configured group to match. Repeatable. Unlisted groups are dropped.
    #[arg(long = "group")]
    pub groups: Vec<String>,

    /// The exact discovery JSON pinned by `ee team idp set`. Its `jwks_uri`
    /// is the only key source authorized for signature verification.
    #[arg(long, value_name = "PATH")]
    pub discovery_json: PathBuf,

    /// Absolute CA bundle used to pin TLS for the discovery-bound JWKS URL.
    #[arg(long, value_name = "PATH")]
    pub ca_bundle: Option<PathBuf>,

    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

/// Arguments for `ee team members revalidate`.
#[derive(Clone, Debug, Eq, Parser, PartialEq)]
pub struct TeamMembersRevalidateArgs {
    /// Database path. Defaults to <workspace>/.ee/ee.db.
    #[arg(long, value_name = "PATH")]
    pub database: Option<PathBuf>,
}

pub fn handle_team<W, E>(
    cli: &Cli,
    command: &TeamCommand,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    match command {
        TeamCommand::Create(args) => handle_team_create(cli, args, stdout, stderr),
        TeamCommand::Status(args) => handle_team_status(cli, args, stdout, stderr),
        TeamCommand::Invite(args) => handle_team_invite(cli, args, stdout, stderr),
        TeamCommand::Join(args) => handle_team_join(cli, args, stdout, stderr),
        TeamCommand::Revoke(args) => handle_team_revoke(cli, args, stdout, stderr),
        TeamCommand::Share(TeamShareCommand::History(args)) => {
            handle_team_share_history(cli, args, stdout, stderr)
        }
        TeamCommand::Share(TeamShareCommand::Bodies(args)) => {
            handle_team_share_bodies(cli, args, stdout, stderr)
        }
        TeamCommand::Unshare(TeamUnshareCommand::Bodies(args)) => {
            handle_team_unshare_bodies(cli, args, stdout, stderr)
        }
        TeamCommand::Members(TeamMembersCommand::List(args)) => {
            handle_team_members_list(cli, args, stdout, stderr)
        }
        TeamCommand::Members(TeamMembersCommand::Remove(args)) => {
            handle_team_members_remove(cli, args, stdout, stderr)
        }
        TeamCommand::Members(TeamMembersCommand::AddNode(args)) => {
            handle_team_members_add_node(cli, args, stdout, stderr)
        }
        TeamCommand::Members(TeamMembersCommand::RotateKey(args)) => {
            handle_team_members_rotate_key(cli, args, stdout, stderr)
        }
        TeamCommand::Members(TeamMembersCommand::Reconcile(args)) => {
            handle_team_members_reconcile(cli, args, stdout, stderr)
        }
        TeamCommand::Members(TeamMembersCommand::Revalidate(args)) => {
            handle_team_members_revalidate(cli, args, stdout, stderr)
        }
        TeamCommand::Idp(TeamIdpCommand::Require(args)) => {
            handle_team_idp_require(cli, args, stdout, stderr)
        }
        TeamCommand::Idp(TeamIdpCommand::Status(args)) => {
            handle_team_idp_status(cli, args, stdout, stderr)
        }
        TeamCommand::Idp(TeamIdpCommand::Set(args)) => {
            handle_team_idp_set(cli, args, stdout, stderr)
        }
        TeamCommand::Idp(TeamIdpCommand::Device(args)) => {
            handle_team_idp_device(cli, args, stdout, stderr)
        }
        TeamCommand::Idp(TeamIdpCommand::Attest(args)) => {
            handle_team_idp_attest(cli, args, stdout, stderr)
        }
        TeamCommand::Leave(args) => handle_team_leave(cli, args, stdout, stderr),
        TeamCommand::Sync(args) => handle_team_sync(cli, args, stdout, stderr),
        TeamCommand::Pause(args) => handle_team_pause(cli, args, stdout, stderr),
        TeamCommand::Resume(args) => handle_team_resume(cli, args, stdout, stderr),
        TeamCommand::Activity(args) => handle_team_activity(cli, args, stdout, stderr),
        TeamCommand::Projects(TeamProjectsCommand::Share(args)) => {
            handle_team_projects_share(cli, args, stdout, stderr)
        }
        TeamCommand::Projects(TeamProjectsCommand::Adopt(args)) => {
            handle_team_projects_adopt(cli, args, stdout, stderr)
        }
        TeamCommand::Projects(TeamProjectsCommand::List(args)) => {
            handle_team_projects_list(cli, args, stdout, stderr)
        }
        TeamCommand::Projects(TeamProjectsCommand::Reconcile(args)) => {
            handle_team_projects_reconcile(cli, args, stdout, stderr)
        }
        TeamCommand::Fetch(TeamFetchCommand::Body(args)) => {
            handle_team_fetch_body(cli, args, stdout, stderr)
        }
        TeamCommand::Steward(TeamStewardCommand::RunOnce(args)) => {
            handle_team_steward_run_once(cli, args, stdout, stderr)
        }
        TeamCommand::Doctor(args) => handle_team_doctor(cli, args, stdout, stderr),
        TeamCommand::Credentials(TeamCredentialsCommand::Backup(args)) => {
            handle_team_credentials_backup(cli, args, stdout, stderr)
        }
        TeamCommand::Credentials(TeamCredentialsCommand::Restore(args)) => {
            handle_team_credentials_restore(cli, args, stdout, stderr)
        }
        TeamCommand::Port(TeamPortCommand::Show(args)) => {
            handle_team_port_show(cli, args, stdout, stderr)
        }
        TeamCommand::Port(TeamPortCommand::Migrate(args)) => {
            handle_team_port_migrate(cli, args, stdout, stderr)
        }
    }
}

fn handle_team_create<W, E>(
    cli: &Cli,
    args: &TeamCreateArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let produced_at = chrono::Utc::now().to_rfc3339();
    let workspace_path = cli.resolve_workspace();
    match create_local_team_with_store(
        &connection,
        &workspace_id,
        &args.name,
        &produced_at,
        Some(&workspace_path),
    ) {
        Ok(report) => {
            let human = format!(
                "Team {}: {}\n  team_id: {}\n  origin_node_id: {}\n  hello_port: {}\n  genesis: {}\nNext:\n  {}\n",
                if report.created {
                    "created"
                } else {
                    "already exists"
                },
                report.team.display_name,
                report.team.team_id,
                report.team.origin_node_id,
                report.team.hello_port,
                report.team.genesis_event_id,
                report.next_commands.join("\n  ")
            );
            write_team_report(cli, &report, &human, stdout)
        }
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to create team: {error}"),
                repair: Some("ee init --workspace . && ee migrate run --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_status<W, E>(
    cli: &Cli,
    args: &TeamStatusArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    match local_team_status(&connection) {
        Ok(report) => {
            let as_of = chrono::Utc::now();
            let freshness = collect_team_member_freshness(&connection, &report.members, as_of);
            let human = render_team_status_human(&report, &freshness, as_of);
            match inject_team_member_freshness(&report, &freshness) {
                Ok(data) => write_team_report(cli, &data, &human, stdout),
                Err(error) => write_domain_error(
                    &DomainError::Storage {
                        message: format!("Failed to serialize team status: {error}"),
                        repair: Some("ee team status --workspace . --json".to_owned()),
                    },
                    cli.renderer(),
                    stdout,
                    stderr,
                ),
            }
        }
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to read team status: {error}"),
                repair: Some("ee migrate run --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

const DEFAULT_INVITE_TTL_SECS: u32 = 72 * 60 * 60;

fn parse_invite_ttl(raw: &str) -> Result<u32, &'static str> {
    let mut chars = raw.chars();
    let scale = match chars.next_back() {
        Some('s') => 1,
        Some('m') => 60,
        Some('h') => 3600,
        Some('d') => 86400,
        _ => return Err("expected a lifetime such as 30m or 72h"),
    };
    let digits = chars.as_str();
    digits
        .parse::<u32>()
        .ok()
        .and_then(|n| n.checked_mul(scale))
        .filter(|seconds| *seconds > 0 && digits.bytes().all(|b| b.is_ascii_digit()))
        .ok_or("expected a positive lifetime representable in seconds")
}

fn invite_route_error() -> DomainError {
    DomainError::Storage {
        message: "No responder confirmed this invite's workspace and endpoint.".to_owned(),
        repair: Some("Check the listener address and retry without --no-wait.".to_owned()),
    }
}

struct InviteBroker {
    request: crate::mesh::responder_broker::ResponderControlRequest,
    address: std::net::SocketAddr,
}

impl InviteBroker {
    fn confirm(&mut self, invite_id: Option<&str>) -> Result<bool, DomainError> {
        use crate::mesh::responder_broker::{
            default_responder_control_socket_path, submit_responder_control_request,
        };
        self.request.invite_id = invite_id.map(str::to_owned);
        self.request.nonce = uuid::Uuid::now_v7().as_simple().to_string();
        let response = submit_responder_control_request(
            &default_responder_control_socket_path(),
            &self.request,
        )
        .map_err(|_| invite_route_error())?;
        if !response.ok
            || response.nonce != self.request.nonce
            || response.registered_routes == 0
            || !response.bound_addresses.contains(&self.address.to_string())
        {
            return Err(invite_route_error());
        }
        match (invite_id, response.code.as_deref()) {
            (None, Some("invite_route")) | (Some(_), Some("invite_pending")) => Ok(false),
            (Some(_), Some("invite_redeemed")) => Ok(true),
            _ => Err(invite_route_error()),
        }
    }
}

enum InviteRoute {
    Foreground(std::net::TcpListener),
    Broker(Box<InviteBroker>),
}

fn prepare_invite(
    cli: &Cli,
    args: &TeamInviteArgs,
    connection: &DbConnection,
    workspace_id: &str,
) -> Result<(TeamInviteReport, InviteRoute, std::time::Instant), DomainError> {
    use crate::mesh::responder_broker::{
        RESPONDER_CONTROL_SCHEMA_V1, ResponderControlOp, ResponderControlRequest,
    };
    let workspace = cli.resolve_workspace();
    let failure = |error: crate::mesh::origin_stream::OriginStreamError| DomainError::Storage {
        message: format!("Cannot prepare the team invite. {error}"),
        repair: Some("ee team status --workspace . --json".to_owned()),
    };
    let team = crate::mesh::team::load_local_teams(connection)
        .map_err(failure)?
        .into_iter()
        .next()
        .ok_or_else(|| DomainError::Storage {
            message: "Create a team before issuing an invite.".to_owned(),
            repair: Some("ee team create --name <name> --workspace .".to_owned()),
        })?;
    if let Some(label) = &args.label
        && (label.trim().is_empty() || label.chars().any(char::is_control))
    {
        return Err(DomainError::Usage {
            message: "The display label must be nonempty and contain no control characters."
                .to_owned(),
            repair: None,
        });
    }
    let resumed = args
        .resume
        .as_deref()
        .map(|id| resume_pending_invite(connection, id, &chrono::Utc::now().to_rfc3339()))
        .transpose()
        .map_err(failure)?;
    let endpoint = resumed
        .as_ref()
        .map(|r| r.endpoint.clone())
        .or_else(|| args.endpoint.clone())
        .or_else(|| probe_local_tailscale_for_team().self_tailscale_ip)
        .ok_or_else(|| DomainError::Usage {
            message: "An endpoint or a local Tailscale address is required.".to_owned(),
            repair: Some("ee team invite --endpoint <ip-or-ip:port> --workspace .".to_owned()),
        })?;
    let address =
        crate::mesh::bootstrap_envelope::parse_live_peer_endpoint(&endpoint, team.hello_port)
            .filter(|addr| addr.port() != 0)
            .ok_or_else(|| DomainError::Usage {
                message: "The invite needs a usable TCP address and a nonzero port.".to_owned(),
                repair: None,
            })?;
    if resumed
        .as_ref()
        .is_some_and(|r| r.team_id != team.team_id || r.hello_port != team.hello_port)
    {
        return Err(invite_route_error());
    }
    // Bind before minting. A busy port alone says nothing about who owns it.
    let listener = if args.no_wait {
        None
    } else {
        match std::net::TcpListener::bind(address) {
            Ok(listener) => Some(listener),
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => None,
            Err(error) => {
                return Err(DomainError::Storage {
                    message: format!("Cannot bind the invite listener. {error}"),
                    repair: Some("Check the local address and port.".to_owned()),
                });
            }
        }
    };
    let mut route = if let Some(listener) = listener {
        InviteRoute::Foreground(listener)
    } else {
        let mut broker = InviteBroker {
            address,
            request: ResponderControlRequest {
                schema: RESPONDER_CONTROL_SCHEMA_V1.to_owned(),
                op: ResponderControlOp::InviteRoute,
                nonce: String::new(),
                invite_id: None,
                workspace_id: workspace_id.to_owned(),
                team_id: team.team_id,
                responder_node_id: team.origin_node_id,
                workspace_path: workspace.canonicalize().map_err(|_| invite_route_error())?,
                database_path: std::path::Path::new(connection.path())
                    .canonicalize()
                    .map_err(|_| invite_route_error())?,
                peer_handles: Vec::new(),
                committed_port: team.hello_port,
            },
        };
        broker.confirm(None)?;
        InviteRoute::Broker(Box::new(broker))
    };
    let started = std::time::Instant::now();
    let now = chrono::Utc::now();
    let mut report = if let Some(report) = resumed {
        report
    } else {
        let seconds = args.ttl.unwrap_or(DEFAULT_INVITE_TTL_SECS);
        let expiry = now + chrono::Duration::seconds(i64::from(seconds));
        mint_team_invite_with_store(
            connection,
            &endpoint,
            &now.to_rfc3339(),
            &expiry.to_rfc3339(),
            Some(&workspace),
        )
        .map_err(failure)?
    };
    let remaining = chrono::DateTime::parse_from_rfc3339(&report.expires_at)
        .map_err(|_| invite_route_error())?
        .signed_duration_since(now)
        .to_std()
        .map_err(|_| invite_route_error())?;
    let deadline = started
        .checked_add(remaining)
        .ok_or_else(invite_route_error)?;
    let ready = match &mut route {
        InviteRoute::Broker(broker) => matches!(broker.confirm(Some(&report.invite_id)), Ok(false)),
        InviteRoute::Foreground(_) => true,
    };
    if !ready || std::time::Instant::now() >= deadline {
        // The broker can disappear between the route preflight and mint.
        // Revoke only a new, undisclosed invite. Never revoke a resumed one.
        if args.resume.is_none() {
            revoke_team_invite(
                connection,
                &report.invite_id,
                &chrono::Utc::now().to_rfc3339(),
            )
            .map_err(failure)?;
        }
        return Err(invite_route_error());
    }
    report.display_label.clone_from(&args.label);
    Ok((report, route, deadline))
}

fn handle_team_invite<W, E>(
    cli: &Cli,
    args: &TeamInviteArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let (mut report, route, deadline) = match prepare_invite(cli, args, &connection, &workspace_id)
    {
        Ok(prepared) => prepared,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let foreground = matches!(route, InviteRoute::Foreground(_));
    let wait = foreground || args.wait || args.resume.is_some();
    let resume = format!(
        "ee team invite --wait --resume {} --workspace .",
        report.invite_id
    );
    let human = matches!(
        cli.renderer(),
        output::Renderer::Human | output::Renderer::Markdown
    );
    if args.resume.is_none() {
        // A fresh invite has exactly one secret-bearing output. Flush it
        // before accepting the join. A resumed waiter emits only its result.
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct ReadyInvite<'a> {
            #[serde(flatten)]
            report: &'a TeamInviteReport,
            route: &'static str,
            waiting: bool,
            resume_command: &'a str,
        }
        let exit = if human {
            let label = report.display_label.as_deref().unwrap_or("unbound");
            let message = zeroize::Zeroizing::new(format!(
                "Invite for {} ({label})\n{}\nExpires {}\nCode  {}\nJoin with ee team join --invite-stdin --workspace .\nResume with {resume}\n",
                report.team_id, report.unbound_warning, report.expires_at, report.invite_code,
            ));
            write_stdout(stdout, &message)
        } else {
            let ready = ReadyInvite {
                report: &report,
                route: if foreground { "foreground" } else { "broker" },
                waiting: wait,
                resume_command: &resume,
            };
            write_team_report(cli, &ready, "", stdout)
        };
        zeroize::Zeroize::zeroize(&mut report.invite_code);
        if exit != ProcessExitCode::Success {
            return exit;
        }
        if stdout.flush().is_err() {
            return ProcessExitCode::Usage;
        }
        if !wait {
            return ProcessExitCode::Success;
        }
    }
    let result = match route {
        InviteRoute::Foreground(listener) => serve_one_bootstrap_join_with_store(
            &connection,
            &workspace_id,
            &listener,
            deadline.saturating_duration_since(std::time::Instant::now()),
            Some(&cli.resolve_workspace()),
            Some(&report.invite_id),
        )
        .map(|grant| {
            report.granted = Some(grant);
            if serve_one_invite_first_sync(
                &connection,
                &workspace_id,
                &listener,
                std::time::Duration::from_secs(15),
            )
            .is_ok()
            {
                report.first_sync_served = true;
                report.mesh_primitives.push("mesh_sync");
            }
        })
        .map_err(|_| ()),
        InviteRoute::Broker(mut broker) => loop {
            if std::time::Instant::now() >= deadline {
                break Err(());
            }
            match broker.confirm(Some(&report.invite_id)) {
                Ok(true) => break Ok(()),
                Ok(false) => std::thread::sleep(std::time::Duration::from_millis(250)),
                Err(_) => break Err(()),
            }
        },
    };
    if result.is_err() {
        // Record the deadline even if the host clock moved back while
        // the foreground listener was waiting.
        let error = if std::time::Instant::now() < deadline {
            DomainError::Storage {
                message: "Could not confirm invite redemption. Check the invite status.".to_owned(),
                repair: Some(format!("If still pending, resume with {resume}")),
            }
        } else {
            let recorded = connection.raise_team_invite_auth_floor(
                &report.team_id,
                &report.expires_at,
                &report.expires_at,
            );
            let message = if recorded.is_ok() {
                "The invite deadline elapsed before redemption could be confirmed."
            } else {
                "The invite deadline elapsed and its authorization clock could not be saved."
            };
            DomainError::Storage {
                message: message.to_owned(),
                repair: Some(
                    "Check the invite status with ee team status --workspace .".to_owned(),
                ),
            }
        };
        if args.resume.is_none() && !human {
            let _ = writeln!(stderr, "{}", output::error_response_json(&error));
            return error.exit_code();
        }
        return write_domain_error(&error, cli.renderer(), stdout, stderr);
    }
    if args.resume.is_none() && !human {
        return ProcessExitCode::Success;
    }
    let sync = if report.first_sync_served {
        "served"
    } else {
        "not confirmed"
    };
    write_team_report(
        cli,
        &report,
        &format!("Invite redeemed. First sync {sync}.\n"),
        stdout,
    )
}

fn handle_team_revoke<W, E>(
    cli: &Cli,
    args: &TeamRevokeArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let revoked_at = chrono::Utc::now().to_rfc3339();
    if args.all_before_floor {
        return match revoke_team_invites_before_floor(&connection, &revoked_at) {
            Ok(revoked) => {
                let report = json!({
                    "schema": "ee.team.revoke.v1",
                    "command": "team revoke",
                    "allBeforeFloor": true,
                    "revokedCount": revoked,
                    "revokedAt": revoked_at,
                    "meshPrimitives": ["team_pending_invites.revoke", "team_invite_auth_floor"],
                });
                write_team_report(
                    cli,
                    &report,
                    &format!("{revoked} pending invite(s) below the authorization floor revoked\n"),
                    stdout,
                )
            }
            Err(error) => write_domain_error(
                &DomainError::Storage {
                    message: format!("Failed to revoke invites before the floor: {error}"),
                    repair: Some("ee team doctor --workspace . --json".to_owned()),
                },
                cli.renderer(),
                stdout,
                stderr,
            ),
        };
    }
    let Some(invite_id) = args.invite_id.as_deref() else {
        return write_domain_error(
            &DomainError::Usage {
                message: "invite revoke requires --invite-id or --all-before-floor".to_owned(),
                repair: Some("ee team revoke --invite-id <id> --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        );
    };
    match revoke_team_invite(&connection, invite_id, &revoked_at) {
        Ok(true) => {
            let report = json!({
                "schema": "ee.team.revoke.v1",
                "command": "team revoke",
                "inviteId": invite_id,
                "revoked": true,
                "revokedAt": revoked_at,
                "meshPrimitives": ["team_pending_invites.revoke", "team_invite_auth_floor"],
            });
            write_team_report(
                cli,
                &report,
                &format!("Invite {invite_id} revoked\n"),
                stdout,
            )
        }
        Ok(false) => write_domain_error(
            &DomainError::Storage {
                message: format!("Invite {invite_id} is not pending"),
                repair: Some("ee team invite --endpoint <ip> --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to revoke invite: {error}"),
                repair: Some("ee team status --workspace . --json".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_share_history<W, E>(
    cli: &Cli,
    args: &TeamShareHistoryArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let produced_at = chrono::Utc::now().to_rfc3339();
    let workspace_path = cli.resolve_workspace();
    match share_team_history(
        &connection,
        &workspace_id,
        &produced_at,
        args.confirm,
        args.limit,
        Some(&workspace_path),
    ) {
        Ok(report) => {
            let human = if report.confirmed {
                format!(
                    "History projected: {} new, {} already shared\n  team_id: {}\n  consent: {}\n",
                    report.projected_count,
                    report.skipped_count,
                    report.team_id,
                    report.consent_hash
                )
            } else {
                format!(
                    "History preview: {} candidates ({} already shared)\n  team_id: {}\n  consent: {}\nNext:\n  ee team share history --confirm --workspace .\n",
                    report.candidate_count,
                    report.skipped_count,
                    report.team_id,
                    report.consent_hash
                )
            };
            write_team_report(cli, &report, &human, stdout)
        }
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to share team history: {error}"),
                repair: Some("ee team create --name \"<team>\" --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_share_bodies<W, E>(
    cli: &Cli,
    args: &TeamShareBodiesArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let produced_at = chrono::Utc::now().to_rfc3339();
    let workspace_path = cli.resolve_workspace();
    let stdin_token = if args.token_stdin {
        match crate::mesh::lane_grant::read_bounded_token(&mut std::io::stdin().lock()) {
            Ok(token) => Some(token.expose_bearer()),
            Err(error) => {
                return write_domain_error(
                    &DomainError::Usage {
                        message: format!("Failed to read bounded body token from stdin: {error}"),
                        repair: Some(
                            "ee team share bodies --confirm --token-stdin --workspace .".to_owned(),
                        ),
                    },
                    cli.renderer(),
                    stdout,
                    stderr,
                );
            }
        }
    } else {
        None
    };
    match share_team_bodies_represented(
        &connection,
        &workspace_id,
        &produced_at,
        args.confirm,
        args.limit,
        Some(&workspace_path),
        args.issue_token,
        stdin_token.as_deref(),
        &args.representation,
    ) {
        Ok(report) => {
            let human = if report.confirmed {
                format!(
                    "Bodies published: {} new, {} already cached\n  team_id: {}\n  representation: {}\n  consent: {}\n",
                    report.published_count,
                    report.skipped_count,
                    report.team_id,
                    report.representation,
                    report.consent_hash
                )
            } else {
                format!(
                    "Body preview: {} candidates ({} already cached)\n  team_id: {}\n  representation: {}\n  consent: {}\nNext:\n  1. Request a bearer with ee team share bodies --issue-token --representation {} --workspace . --json\n  2. Review the same preview, then pipe its approvalToken to ee team share bodies --confirm --token-stdin --representation {} --workspace .\n",
                    report.candidate_count,
                    report.skipped_count,
                    report.team_id,
                    report.representation,
                    report.consent_hash,
                    report.representation,
                    report.representation
                )
            };
            write_team_report(cli, &report, &human, stdout)
        }
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to share team bodies: {error}"),
                repair: Some("ee team share history --workspace . --json".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_unshare_bodies<W, E>(
    cli: &Cli,
    args: &TeamUnshareBodiesArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    if !args.confirm {
        return write_domain_error(
            &DomainError::Storage {
                message: "Unshare bodies requires --confirm".to_owned(),
                repair: Some("ee team unshare bodies --confirm --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        );
    }
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let produced_at = chrono::Utc::now().to_rfc3339();
    match unshare_team_bodies(&connection, &workspace_id, &produced_at) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Unshared {} body cache row(s) (bytes not erased)\n  team_id: {}\n",
                report.published_count, report.team_id
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to unshare team bodies: {error}"),
                repair: Some("ee team share bodies --workspace . --json".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_members_list<W, E>(
    cli: &Cli,
    args: &TeamMembersListArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    handle_team_status(
        cli,
        &TeamStatusArgs {
            database: args.database.clone(),
        },
        stdout,
        stderr,
    )
}

fn removal_refusal(
    cli: &Cli,
    args: &TeamMembersRemoveArgs,
    code: &str,
    message: &str,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> ProcessExitCode {
    let id = if args.member_id.starts_with("mbr_")
        && args.member_id.len() == 36
        && args.member_id[4..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        args.member_id.as_str()
    } else {
        "<member-id>"
    };
    let preview = format!("ee team members remove --member-id {id} --preview --workspace . --json");
    let repair = format!(
        "Check ee team members list and team pause status. In the same workspace and database, review {preview} and pass data.previewHash with --preview-hash."
    );
    let mode = super::ErrorRenderMode::from(cli.renderer());
    if mode == super::ErrorRenderMode::Human {
        let _ = writeln!(stderr, "{code}  {message}\n{repair}");
    } else {
        let error = json!({
            "schema": crate::models::ERROR_SCHEMA_V2,
            "error": {
                "code": code, "severity": "medium", "message": message,
                "repair": repair, "repairKind": "actionable",
                "details": {"previewCommand": preview}
            }
        });
        super::write_machine_error_payload(mode, &error, stdout);
    }
    ProcessExitCode::Usage
}

fn handle_team_members_remove<W, E>(
    cli: &Cli,
    args: &TeamMembersRemoveArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let interactive = matches!(cli.renderer(), output::Renderer::Human)
        && std::io::stdin().is_terminal()
        && std::io::stderr().is_terminal();
    if !args.preview && args.preview_hash.is_none() && !interactive {
        return removal_refusal(
            cli,
            args,
            "team_member_removal_confirmation_required",
            "Removal requires a reviewed --preview-hash or terminal confirmation.",
            stdout,
            stderr,
        );
    }
    let workspace_path = cli.resolve_workspace();
    let review = || -> Result<_, DomainError> {
        let path = crate::core::config_surface::resolve_workspace_database_path_or_domain(
            &workspace_path,
            args.database.as_deref(),
        )?;
        let unavailable = || DomainError::Storage {
            message: "Could not read team membership for removal.".to_owned(),
            repair: Some("ee team doctor --workspace . --json".to_owned()),
        };
        let db = DbConnection::open_file_read_only(&path).map_err(|_| unavailable())?;
        let id = crate::mesh::foreground_cli::resolve_store_workspace_id(&db, &workspace_path)
            .map_err(|_| unavailable())?;
        crate::mesh::team::preview_team_member_removal(&db, &id, &args.member_id)
            .map_err(|_| unavailable())
    };
    let stale = |out: &mut W, err: &mut E| {
        removal_refusal(
            cli,
            args,
            "team_member_removal_preview_stale",
            "The reviewed removal no longer matches this team. Nothing was removed.",
            out,
            err,
        )
    };
    let report = match review() {
        Ok(Some(report)) => report,
        Ok(None) if args.preview_hash.is_some() => return stale(stdout, stderr),
        Ok(None) => {
            return removal_refusal(
                cli,
                args,
                "team_member_removal_unavailable",
                "Choose an active peer on an unpaused local team. To leave yourself, use ee team leave.",
                stdout,
                stderr,
            );
        }
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    if args
        .preview_hash
        .as_deref()
        .is_some_and(|hash| hash != report.preview_hash)
    {
        return stale(stdout, stderr);
    }
    if args.preview || interactive {
        let Ok(review_text) = serde_json::to_string_pretty(&report) else {
            return removal_refusal(
                cli,
                args,
                "team_member_removal_unavailable",
                "Could not render the complete review.",
                stdout,
                stderr,
            );
        };
        if args.preview {
            return write_team_report(cli, &report, &format!("{review_text}\n"), stdout);
        }
        if write!(stderr, "{review_text}\nType yes to remove this member: ").is_err()
            || stderr.flush().is_err()
            || read_bounded_line(std::io::stdin().lock(), 3, "confirmation").as_deref() != Ok("yes")
        {
            return removal_refusal(
                cli,
                args,
                "team_member_removal_confirmation_required",
                "Removal cancelled. Nothing was changed.",
                stdout,
                stderr,
            );
        }
    }
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let produced_at = chrono::Utc::now().to_rfc3339();
    match remove_team_member(
        &connection,
        &workspace_id,
        &args.member_id,
        &report.preview_hash,
        &produced_at,
        Some(&workspace_path),
    ) {
        Ok(None) => stale(stdout, stderr),
        Ok(Some(report)) => write_team_report(
            cli,
            &report,
            &format!(
                "Removed {} from {}.\nAcknowledged {:?}\nPending {:?}\n{}\n",
                report.member_id, report.team_id, report.acknowledged_member_ids,
                report.pending_member_ids, report.warning
            ),
            stdout,
        ),
        Err(_) => write_domain_error(
            &DomainError::Storage {
                message: "Could not commit the signed team removal.".to_owned(),
                repair: Some("Check the local signing key and clock with ee team doctor --workspace . --json, then preview again.".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_members_add_node<W, E>(
    cli: &Cli,
    args: &TeamMembersAddNodeArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let produced_at = chrono::Utc::now().to_rfc3339();
    let workspace_path = cli.resolve_workspace();
    match add_local_team_node(
        &connection,
        &workspace_id,
        &produced_at,
        Some(&workspace_path),
    ) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Added node {}\n  team_id: {}\n",
                report.origin_node_id, report.team_id
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to add node: {error}"),
                repair: Some("ee team create --name \"<team>\" --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_members_rotate_key<W, E>(
    cli: &Cli,
    args: &TeamMembersRotateKeyArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let produced_at = chrono::Utc::now().to_rfc3339();
    let workspace_path = cli.resolve_workspace();
    match rotate_local_signing_key(&connection, &workspace_id, &produced_at, &workspace_path) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Rotated signing key for {}\n  {}\n",
                report.origin_node_id, report.state
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to rotate signing key: {error}"),
                repair: Some("ee team create --name \"<team>\" --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_members_reconcile<W, E>(
    cli: &Cli,
    args: &TeamMembersReconcileArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    match reconcile_local_team_membership(&connection, &workspace_id) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Reconciled {}: {} addition(s), {} removal(s) from {} event(s)\n",
                report.team_id,
                report.applied_additions,
                report.applied_removals,
                report.inspected_events
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to reconcile membership: {error}"),
                repair: Some("ee team status --workspace . --json".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_leave<W, E>(
    cli: &Cli,
    args: &TeamLeaveArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    if !args.confirm {
        return write_domain_error(
            &DomainError::Storage {
                message: "Leave requires --confirm".to_owned(),
                repair: Some("ee team leave --confirm --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        );
    }
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let produced_at = chrono::Utc::now().to_rfc3339();
    let workspace_path = cli.resolve_workspace();
    match leave_local_team(
        &connection,
        &workspace_id,
        &produced_at,
        Some(&workspace_path),
    ) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!("Left team {}\n", report.team_id),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to leave team: {error}"),
                repair: Some("ee team status --workspace . --json".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_sync<W, E>(
    cli: &Cli,
    args: &TeamSyncArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    match any_local_team_paused(&connection) {
        Ok(true) => {
            return write_domain_error(
                &DomainError::Storage {
                    message: "Team is paused".to_owned(),
                    repair: Some("ee team resume --confirm --workspace .".to_owned()),
                },
                cli.renderer(),
                stdout,
                stderr,
            );
        }
        Ok(false) => {}
        Err(error) => {
            return write_domain_error(
                &DomainError::Storage {
                    message: format!("Failed to read team posture: {error}"),
                    repair: Some("ee team status --workspace . --json".to_owned()),
                },
                cli.renderer(),
                stdout,
                stderr,
            );
        }
    }
    super::mesh::handle_mesh_sync(
        cli,
        &super::mesh::MeshSyncArgs {
            database: args.database.clone(),
            once: true,
            cadence_ms: 0,
            peer_concurrency: 1,
            body_fetch_budget_bytes: 65_536,
            stale_read_window_ms: 5_000,
            time_budget_ms: crate::mesh::foreground_cli::FOREGROUND_SYNC_TIME_BUDGET_MS,
        },
        stdout,
        stderr,
    )
}

fn handle_team_pause<W, E>(
    cli: &Cli,
    args: &TeamPauseArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    handle_team_posture(cli, args.database.as_deref(), true, stdout, stderr)
}

fn handle_team_resume<W, E>(
    cli: &Cli,
    args: &TeamResumeArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    if !args.confirm {
        return write_domain_error(
            &DomainError::Storage {
                message: "Resume requires --confirm".to_owned(),
                repair: Some("ee team resume --confirm --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        );
    }
    handle_team_posture(cli, args.database.as_deref(), false, stdout, stderr)
}

fn resolve_team_activity_since(
    raw: Option<&str>,
    json: bool,
) -> Result<Option<String>, DomainError> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if let Ok(stamp) = chrono::DateTime::parse_from_rfc3339(raw) {
        return Ok(Some(stamp.with_timezone(&chrono::Utc).to_rfc3339()));
    }
    if json {
        return Err(DomainError::Usage {
            message: "JSON --since must be an RFC 3339 timestamp.".to_owned(),
            repair: Some(
                "Use --since 2026-08-13T00:00:00Z. Relative durations such as 2h are human-only."
                    .to_owned(),
            ),
        });
    }
    let now = chrono::Utc::now();
    let resolved = parse_human_activity_since(raw, now)?;
    Ok(Some(resolved.to_rfc3339()))
}

fn parse_human_activity_since(
    raw: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<chrono::DateTime<chrono::Utc>, DomainError> {
    let trimmed = raw.trim().strip_prefix('+').unwrap_or(raw.trim());
    let usage = || DomainError::Usage {
        message: format!("since must be RFC 3339 or a relative duration such as 2h, not {raw:?}"),
        repair: Some("Use 2026-08-13T00:00:00Z, 2h, 30m, or 7d.".to_owned()),
    };
    let (amount, unit) = trimmed.split_at(trimmed.len().saturating_sub(1));
    let amount: i64 = amount.parse().map_err(|_| usage())?;
    if amount < 0 {
        return Err(usage());
    }
    let duration = match unit {
        "s" => chrono::Duration::seconds(amount),
        "m" => chrono::Duration::minutes(amount),
        "h" => chrono::Duration::hours(amount),
        "d" => chrono::Duration::days(amount),
        _ => return Err(usage()),
    };
    now.checked_sub_signed(duration).ok_or_else(usage)
}

fn handle_team_activity<W, E>(
    cli: &Cli,
    args: &TeamActivityArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let since = match resolve_team_activity_since(args.since.as_deref(), cli.wants_json()) {
        Ok(since) => since,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    match list_team_activity(
        &connection,
        &workspace_id,
        &args.as_of,
        args.limit,
        args.member.as_deref(),
        args.project.as_deref(),
        since.as_deref(),
        args.cursor.as_deref(),
    ) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Team activity {}: {} event(s) as-of {}{}\n",
                report.team_id,
                report.event_count,
                report.as_of,
                report
                    .since
                    .as_deref()
                    .map(|since| format!(" since {since}"))
                    .unwrap_or_default()
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to list team activity: {error}"),
                repair: Some("ee team status --workspace . --json".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_projects_share<W, E>(
    cli: &Cli,
    args: &TeamProjectsShareArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let produced_at = chrono::Utc::now().to_rfc3339();
    let workspace_path = cli.resolve_workspace();
    match share_team_project(
        &connection,
        &workspace_id,
        &args.name,
        &args.path,
        &produced_at,
        Some(&workspace_path),
    ) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "{} project {}\n  team_id: {}\n",
                if report.minted { "Shared" } else { "Existing" },
                report
                    .projects
                    .first()
                    .map(|project| project.project_id.as_str())
                    .unwrap_or("unknown"),
                report.team_id
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to share project: {error}"),
                repair: Some("ee team create --name \"<team>\" --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_projects_adopt<W, E>(
    cli: &Cli,
    args: &TeamProjectsAdoptArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let produced_at = chrono::Utc::now().to_rfc3339();
    match adopt_team_project(
        &connection,
        &args.project_id,
        &args.name,
        &args.path,
        &produced_at,
    ) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!("Adopted {}\n  path: {}\n", args.project_id, args.path),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to adopt project: {error}"),
                repair: Some("ee team projects list --workspace . --json".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_projects_list<W, E>(
    cli: &Cli,
    args: &TeamProjectsListArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    match list_team_projects(&connection) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Team projects {}: {} project(s)\n",
                report.team_id, report.project_count
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to list projects: {error}"),
                repair: Some("ee team create --name \"<team>\" --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_projects_reconcile<W, E>(
    cli: &Cli,
    args: &TeamProjectsReconcileArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    match reconcile_local_team_projects(&connection) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Reconciled {} project row(s) from origin\n",
                report.applied_additions
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to reconcile projects: {error}"),
                repair: Some("ee team create --name \"<team>\" --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_fetch_body<W, E>(
    cli: &Cli,
    args: &TeamFetchBodyArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let workspace_path = cli.resolve_workspace();
    let mut local =
        match fetch_local_team_body(&connection, &workspace_id, &workspace_path, &args.key) {
            Ok(report) => report,
            Err(error) => {
                return write_domain_error(
                    &DomainError::Storage {
                        message: format!("Failed to fetch team body: {error}"),
                        repair: Some("ee team share bodies --workspace . --json".to_owned()),
                    },
                    cli.renderer(),
                    stdout,
                    stderr,
                );
            }
        };
    if local.body_hex.is_none() {
        let database = match crate::core::config_surface::resolve_workspace_database_path_or_domain(
            &workspace_path,
            args.database.as_deref(),
        ) {
            Ok(path) => path,
            Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
        };
        let _ = crate::mesh::foreground_cli::fetch_pending_team_bodies_from_paths(
            &workspace_path,
            &database,
        );
        if let Ok(refreshed) =
            fetch_local_team_body(&connection, &workspace_id, &workspace_path, &args.key)
        {
            local = refreshed;
        }
    }
    let human = if local.body_hex.is_some() {
        format!(
            "Fetched {} ({} bytes)\n",
            local.body_cache_key, local.size_bytes
        )
    } else {
        format!("Body {} is {}\n", local.body_cache_key, local.cache_status)
    };
    write_team_report(cli, &local, &human, stdout)
}

fn handle_team_steward_run_once<W, E>(
    cli: &Cli,
    args: &TeamStewardRunOnceArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let workspace_path = cli.resolve_workspace();
    let plan = match execute_team_steward_once(&connection, Some(&workspace_path)) {
        Ok(plan) => plan,
        Err(error) => {
            return write_domain_error(
                &DomainError::Storage {
                    message: format!("Failed to run team steward: {error}"),
                    repair: Some("ee team status --workspace . --json".to_owned()),
                },
                cli.renderer(),
                stdout,
                stderr,
            );
        }
    };
    if !plan.ran_sync {
        let database = match crate::core::config_surface::resolve_workspace_database_path_or_domain(
            &workspace_path,
            args.database.as_deref(),
        ) {
            Ok(path) => path,
            Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
        };
        let _ = crate::mesh::foreground_cli::fetch_pending_team_bodies_from_paths(
            &workspace_path,
            &database,
        );
        return write_team_report(
            cli,
            &plan,
            &format!(
                "Steward {}: {} (sync skipped)\n  team_id: {}\n",
                plan.outcome, plan.reason, plan.team_id
            ),
            stdout,
        );
    }
    super::mesh::handle_mesh_sync(
        cli,
        &super::mesh::MeshSyncArgs {
            database: args.database.clone(),
            once: true,
            cadence_ms: 0,
            peer_concurrency: 1,
            body_fetch_budget_bytes: 65_536,
            stale_read_window_ms: 5_000,
            time_budget_ms: crate::mesh::foreground_cli::FOREGROUND_SYNC_TIME_BUDGET_MS,
        },
        stdout,
        stderr,
    )
}

fn handle_team_idp_require<W, E>(
    cli: &Cli,
    args: &TeamIdpRequireArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    if !args.tailnet_attested {
        return write_domain_error(
            &DomainError::Usage {
                message: "ee team idp require needs --tailnet-attested".to_owned(),
                repair: Some(
                    "ee team idp require --tailnet-attested [--domain acme.com] --workspace ."
                        .to_owned(),
                ),
            },
            cli.renderer(),
            stdout,
            stderr,
        );
    }
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let produced_at = chrono::Utc::now().to_rfc3339();
    let workspace_path = cli.resolve_workspace();
    match require_tailnet_attested(
        &connection,
        &workspace_id,
        args.domain.as_deref(),
        &produced_at,
        Some(&workspace_path),
    ) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Team IdP policy {} gen {}\n  team_id: {}\n  domain: {}\n",
                report.kind,
                report.policy_generation,
                report.team_id,
                report.allowed_domain.as_deref().unwrap_or("<any>")
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to require tailnet-attested identity: {error}"),
                repair: Some("ee team create --name \"<team>\" --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_idp_status<W, E>(
    cli: &Cli,
    args: &TeamIdpStatusArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    match team_idp_status(&connection) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Team IdP policy {} gen {}\n  team_id: {}\n  domain: {}\n",
                report.kind,
                report.policy_generation,
                report.team_id,
                report.allowed_domain.as_deref().unwrap_or("<any>")
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to read team IdP policy: {error}"),
                repair: Some("ee team create --name \"<team>\" --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_idp_set<W, E>(
    cli: &Cli,
    args: &TeamIdpSetArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let bytes = match std::fs::read(&args.discovery_json) {
        Ok(bytes) => bytes,
        Err(error) => {
            return write_domain_error(
                &DomainError::Usage {
                    message: format!("Failed to read discovery JSON: {error}"),
                    repair: Some(
                        "ee team idp set --issuer https://idp.example --client-id <id> --discovery-json <file> --workspace ."
                            .to_owned(),
                    ),
                },
                cli.renderer(),
                stdout,
                stderr,
            );
        }
    };
    let discovery = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            return write_domain_error(
                &DomainError::Usage {
                    message: format!("Discovery JSON is malformed: {error}"),
                    repair: Some(
                        "provide a local OpenID discovery document; ee does not fetch it"
                            .to_owned(),
                    ),
                },
                cli.renderer(),
                stdout,
                stderr,
            );
        }
    };
    let set_at = chrono::Utc::now().to_rfc3339();
    match set_team_oidc_provider(
        &connection,
        &args.issuer,
        &args.client_id,
        &discovery,
        &set_at,
    ) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Team OIDC provider {} ({})\n  team_id: {}\n",
                report.issuer, report.capability, report.team_id
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to pin OIDC provider: {error}"),
                repair: Some(
                    "ee team idp set --issuer https://idp.example --client-id <id> --discovery-json <file> --workspace ."
                        .to_owned(),
                ),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_idp_device<W, E>(
    cli: &Cli,
    args: &TeamIdpDeviceArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let discovery = match read_json_file(&args.discovery_json) {
        Ok(value) => value,
        Err(error) => {
            return write_domain_error(&error, cli.renderer(), stdout, stderr);
        }
    };
    let authorization = match read_json_file(&args.authorization_json) {
        Ok(value) => value,
        Err(error) => {
            return write_domain_error(&error, cli.renderer(), stdout, stderr);
        }
    };
    if args.execute {
        let ca_bundle = args
            .ca_bundle
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        return match execute_team_idp_token_poll(
            &connection,
            &discovery,
            &authorization,
            &args.curl.to_string_lossy(),
            ca_bundle.as_deref(),
        ) {
            Ok(report) => write_team_report(
                cli,
                &report,
                &format!(
                    "Team device poll {}\n  uri: {}\n  exit: {}\n",
                    report.user_code, report.verification_uri, report.curl_exit_code
                ),
                stdout,
            ),
            Err(error) => write_domain_error(
                &DomainError::Storage {
                    message: format!("Failed to execute device poll: {error}"),
                    repair: Some(
                        "ee team idp set then ee team idp device --execute --workspace ."
                            .to_owned(),
                    ),
                },
                cli.renderer(),
                stdout,
                stderr,
            ),
        };
    }
    match plan_team_idp_device(
        &connection,
        &discovery,
        &authorization,
        &args.curl.to_string_lossy(),
    ) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Team device ceremony {}\n  uri: {}\n  wait: {}s\n",
                report.user_code,
                report
                    .verification_uri_complete
                    .as_deref()
                    .unwrap_or(&report.verification_uri),
                report.first_wait_secs
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to plan device ceremony: {error}"),
                repair: Some(
                    "ee team idp device --discovery-json <file> --authorization-json <file> --workspace ."
                        .to_owned(),
                ),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_idp_attest<W, E>(
    cli: &Cli,
    args: &TeamIdpAttestArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let token = if args.id_token == "-" {
        match read_bounded_id_token_from_stdin() {
            Ok(token) => token,
            Err(error) => {
                return write_domain_error(
                    &DomainError::Usage {
                        message: format!("Failed to read id token from stdin: {error}"),
                        repair: Some(
                            "ee team idp attest --id-token - --discovery-json <file> --workspace ."
                                .to_owned(),
                        ),
                    },
                    cli.renderer(),
                    stdout,
                    stderr,
                );
            }
        }
    } else {
        args.id_token.clone()
    };
    let groups = args.groups.iter().map(String::as_str).collect::<Vec<_>>();
    let checked_at = chrono::Utc::now().to_rfc3339();
    let discovery = match read_json_file(&args.discovery_json) {
        Ok(value) => value,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let jwks_url = match pinned_team_jwks_uri(&connection, &discovery) {
        Ok(url) => url,
        Err(error) => {
            return write_domain_error(
                &DomainError::Storage {
                    message: format!("Failed to authorize JWKS endpoint: {error}"),
                    repair: Some(
                        "ee team idp set --issuer <https-url> --client-id <id> --discovery-json <file> --workspace ."
                            .to_owned(),
                    ),
                },
                cli.renderer(),
                stdout,
                stderr,
            );
        }
    };
    let ca = args
        .ca_bundle
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned());
    let jwks =
        match crate::mesh::idp::fetch_jwks_document("/usr/bin/curl", &jwks_url, ca.as_deref()) {
            Ok(value) => value,
            Err(error) => {
                return write_domain_error(
                    &DomainError::Usage {
                        message: format!("Failed to fetch configured JWKS: {error}"),
                        repair: Some(
                            "verify the pinned discovery jwks_uri and --ca-bundle, then retry"
                                .to_owned(),
                        ),
                    },
                    cli.renderer(),
                    stdout,
                    stderr,
                );
            }
        };
    match attest_local_id_token(
        &connection,
        token.trim(),
        &groups,
        &checked_at,
        &discovery,
        &jwks,
    ) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Team identity attested\n  member: {}\n  subject: {}\n",
                report.member_id, report.subject
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to attest identity: {error}"),
                repair: Some(
                    "ee team idp attest --id-token - --discovery-json <file> --workspace ."
                        .to_owned(),
                ),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn read_json_file(path: &std::path::Path) -> Result<serde_json::Value, DomainError> {
    let bytes = std::fs::read(path).map_err(|error| DomainError::Usage {
        message: format!("Failed to read {}: {error}", path.display()),
        repair: Some("pass a local JSON file; ee does not fetch IdP HTTP".to_owned()),
    })?;
    serde_json::from_slice(&bytes).map_err(|error| DomainError::Usage {
        message: format!("JSON is malformed: {error}"),
        repair: Some("pass a local JSON file; ee does not fetch IdP HTTP".to_owned()),
    })
}

fn handle_team_members_revalidate<W, E>(
    cli: &Cli,
    args: &TeamMembersRevalidateArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let report = probe_local_tailscale_for_team();
    let checked_at = chrono::Utc::now().to_rfc3339();
    match revalidate_team_identities(&connection, &report, &checked_at) {
        Ok(result) => write_team_report(
            cli,
            &result,
            &format!(
                "Team identity revalidate: {} checked, {} attested, {} suspended, {} missing\n  team_id: {}\n",
                result.checked, result.attested, result.suspended, result.missing, result.team_id
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to revalidate team identities: {error}"),
                repair: Some("ee team idp require --tailnet-attested --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn probe_local_tailscale_for_team() -> crate::core::tailscale_probe::TailscaleLocalReport {
    use crate::core::tailscale_probe::{
        SystemTailscaleCliProbeRunner, SystemTailscaleSocketProbeRunner, TailscaleCliProbeConfig,
        TailscaleSocketProbeConfig, probe_tailscale_local_with_runners,
    };
    let mut socket_config = TailscaleSocketProbeConfig::mesh_enabled();
    let mut cli_config = TailscaleCliProbeConfig::mesh_enabled();
    socket_config.platform_hint =
        crate::core::tailscale_probe::TailscalePlatform::parse(Some(std::env::consts::OS));
    cli_config.platform_hint = socket_config.platform_hint;
    let mut socket_runner = SystemTailscaleSocketProbeRunner;
    let mut cli_runner = SystemTailscaleCliProbeRunner;
    probe_tailscale_local_with_runners(
        &socket_config,
        &cli_config,
        &mut socket_runner,
        &mut cli_runner,
    )
}

fn handle_team_credentials_backup<W, E>(
    cli: &Cli,
    args: &TeamCredentialsBackupArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    if !args.passphrase_stdin {
        return write_domain_error(
            &DomainError::Usage {
                message: "Passphrase must be read from stdin via --passphrase-stdin.".to_owned(),
                repair: Some(
                    "printf '%s\\n' \"$PASSPHRASE\" | ee team credentials backup --passphrase-stdin --workspace ."
                        .to_owned(),
                ),
            },
            cli.renderer(),
            stdout,
            stderr,
        );
    }
    let passphrase = match read_private_line(64 * 1024, "Passphrase") {
        Ok(value) => zeroize::Zeroizing::new(value.trim().to_owned()),
        Err(error) => {
            return write_domain_error(
                &DomainError::Usage {
                    message: format!("Failed to read passphrase from stdin: {error}"),
                    repair: Some(
                        "printf '%s\\n' \"$PASSPHRASE\" | ee team credentials backup --passphrase-stdin --workspace ."
                            .to_owned(),
                    ),
                },
                cli.renderer(),
                stdout,
                stderr,
            );
        }
    };
    let workspace_path = cli.resolve_workspace();
    let (output_dir, file_name) =
        match resolve_credential_backup_output(&workspace_path, args.output.as_deref()) {
            Ok(resolved) => resolved,
            Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
        };
    let created_at = chrono::Utc::now().to_rfc3339();
    match crate::mesh::credential_backup::backup_workspace_credentials(
        &workspace_path,
        &output_dir,
        &file_name,
        &passphrase,
        args.overwrite,
        &created_at,
    ) {
        Ok(report) => {
            let human = format!(
                "Credential backup written\n  path: {}\n  pair_slots: {}\n  signing_slots: {}\n  store_present: {}\n",
                report.path, report.pair_count, report.signing_count, report.store_present
            );
            write_team_report(cli, &report, &human, stdout)
        }
        Err(error) => write_domain_error(
            &credential_backup_domain_error(error),
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_credentials_restore<W, E>(
    cli: &Cli,
    args: &TeamCredentialsRestoreArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    if !args.passphrase_stdin {
        return write_domain_error(
            &DomainError::Usage {
                message: "Passphrase must be read from stdin via --passphrase-stdin.".to_owned(),
                repair: Some(
                    "printf '%s\\n' \"$PASSPHRASE\" | ee team credentials restore --input <path> --passphrase-stdin --workspace ."
                        .to_owned(),
                ),
            },
            cli.renderer(),
            stdout,
            stderr,
        );
    }
    let passphrase = match read_private_line(64 * 1024, "Passphrase") {
        Ok(value) => zeroize::Zeroizing::new(value.trim().to_owned()),
        Err(error) => {
            return write_domain_error(
                &DomainError::Usage {
                    message: format!("Failed to read passphrase from stdin: {error}"),
                    repair: Some(
                        "printf '%s\\n' \"$PASSPHRASE\" | ee team credentials restore --input <path> --passphrase-stdin --workspace ."
                            .to_owned(),
                    ),
                },
                cli.renderer(),
                stdout,
                stderr,
            );
        }
    };
    let workspace_path = cli.resolve_workspace();
    let created_at = chrono::Utc::now().to_rfc3339();
    match crate::mesh::credential_backup::restore_workspace_credentials(
        &workspace_path,
        &args.input,
        &passphrase,
        args.overwrite,
        &created_at,
    ) {
        Ok(report) => {
            let human = format!(
                "Credential backup restored\n  path: {}\n  pair_slots: {}\n  signing_slots: {}\n  overwrite: {}\n",
                report.path, report.pair_count, report.signing_count, report.overwrite
            );
            write_team_report(cli, &report, &human, stdout)
        }
        Err(error) => write_domain_error(
            &credential_backup_domain_error(error),
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn resolve_credential_backup_output(
    workspace_path: &std::path::Path,
    output: Option<&std::path::Path>,
) -> Result<(PathBuf, String), DomainError> {
    let default_dir = crate::mesh::credential_backup::mesh_credential_backup_dir(workspace_path);
    let default_name =
        crate::mesh::credential_backup::DEFAULT_CREDENTIAL_BACKUP_FILE_NAME.to_owned();
    let Some(output) = output else {
        return Ok((default_dir, default_name));
    };
    let absolute = if output.is_absolute() {
        output.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| DomainError::Usage {
                message: format!("Failed to resolve backup output path: {error}"),
                repair: Some("Pass an absolute --output path under the workspace.".to_owned()),
            })?
            .join(output)
    };
    let (dir, name) = if absolute.is_dir()
        || output
            .as_os_str()
            .to_string_lossy()
            .ends_with(std::path::MAIN_SEPARATOR)
    {
        (absolute, default_name)
    } else {
        let name = absolute
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| DomainError::Usage {
                message: "Backup output file name is not valid UTF-8.".to_owned(),
                repair: Some("Use a file name such as credentials.backup.v1.json.".to_owned()),
            })?
            .to_owned();
        let dir = absolute
            .parent()
            .map_or_else(|| workspace_path.to_path_buf(), PathBuf::from);
        (dir, name)
    };
    if dir.strip_prefix(workspace_path).is_err() {
        return Err(DomainError::Usage {
            message: format!(
                "Credential backup output {} is outside the workspace {}",
                dir.display(),
                workspace_path.display()
            ),
            repair: Some(
                "Write the encrypted envelope under the workspace (default: .ee/keys/mesh-credential-backup/), then copy the file if you need it elsewhere.".to_owned(),
            ),
        });
    }
    Ok((dir, name))
}

fn credential_backup_domain_error(
    error: crate::mesh::credential_backup::CredentialBackupError,
) -> DomainError {
    use crate::mesh::credential_backup::CredentialBackupError;
    match error {
        CredentialBackupError::Passphrase { message } => DomainError::Usage {
            message,
            repair: Some(
                "Use a passphrase of at least 12 characters on stdin via --passphrase-stdin."
                    .to_owned(),
            ),
        },
        CredentialBackupError::Conflict { message } => DomainError::Usage {
            message,
            repair: Some(
                "ee team credentials restore --input <path> --passphrase-stdin --overwrite --workspace ."
                    .to_owned(),
            ),
        },
        CredentialBackupError::Crypto { message }
        | CredentialBackupError::Malformed { message } => DomainError::Usage {
            message,
            repair: Some(
                "Confirm the passphrase and that the file is an ee.mesh.credentials.backup.v1 envelope."
                    .to_owned(),
            ),
        },
        CredentialBackupError::Io { path, message } => DomainError::Storage {
            message: format!("Credential backup I/O failed at {path}: {message}"),
            repair: Some("ee team doctor --workspace . --json".to_owned()),
        },
        CredentialBackupError::KeyStore(error) => DomainError::Storage {
            message: error.message(),
            repair: Some(error.repair()),
        },
    }
}

fn handle_team_doctor<W, E>(
    cli: &Cli,
    args: &TeamDoctorArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let workspace_path = cli.resolve_workspace();
    match inspect_team_health(&connection, &workspace_id, Some(&workspace_path)) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Team doctor {}: {} check(s)\n",
                report.posture,
                report.checks.len()
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to inspect team health: {error}"),
                repair: Some("ee team status --workspace . --json".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_port_show<W, E>(
    cli: &Cli,
    args: &TeamPortShowArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    match inspect_team_port(&connection) {
        Ok(report) => {
            let previous = report
                .previous_hello_port
                .map_or_else(|| "none".to_owned(), |port| port.to_string());
            write_team_report(
                cli,
                &report,
                &format!(
                    "Team hello port\n  team_id: {}\n  current: {}\n  genesis: {}\n  previous: {previous}\n  generation: {}\n  genesis_event_hash: {}\n  configured: {}\n",
                    report.team_id,
                    report.current_hello_port,
                    report.genesis_hello_port,
                    report.port_generation,
                    report.genesis_event_hash,
                    report.configured_hello_port,
                ),
                stdout,
            )
        }
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to inspect team hello port: {error}"),
                repair: Some("ee team create --name \"<team>\" --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_port_migrate<W, E>(
    cli: &Cli,
    args: &TeamPortMigrateArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    if !args.confirm {
        return write_domain_error(
            &DomainError::Usage {
                message: "Port migrate requires --confirm".to_owned(),
                repair: Some(format!(
                    "ee team port migrate --to {} --confirm --workspace .",
                    args.to
                )),
            },
            cli.renderer(),
            stdout,
            stderr,
        );
    }
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let produced_at = chrono::Utc::now().to_rfc3339();
    let workspace_path = cli.resolve_workspace();
    match migrate_local_team_port(
        &connection,
        &workspace_id,
        args.to,
        &produced_at,
        Some(workspace_path.as_path()),
    ) {
        Ok(report) => {
            let previous = report
                .previous_hello_port
                .map_or_else(|| "none".to_owned(), |port| port.to_string());
            write_team_report(
                cli,
                &report,
                &format!(
                    "Team hello port migrated\n  team_id: {}\n  current: {}\n  previous: {previous}\n  generation: {}\n  genesis_event_hash: {}\n  peer_endpoints_rewritten: {}\n  pair_keys_unchanged: {}\n  grants_unchanged: {}\nNext:\n  ee mesh hello-responder run --workspace .\n  # unset EE_MESH_HELLO_PORT if it still pins the previous port; --port and the env var win over the folded team port\n",
                    report.team_id,
                    report.current_hello_port,
                    report.port_generation,
                    report.genesis_event_hash,
                    report.peer_endpoints_rewritten,
                    report.pair_keys_unchanged,
                    report.grants_unchanged,
                ),
                stdout,
            )
        }
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to migrate team hello port: {error}"),
                repair: Some(format!(
                    "ee team port show --workspace . --json; ee team port migrate --to {} --confirm --workspace .",
                    args.to
                )),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn handle_team_posture<W, E>(
    cli: &Cli,
    database: Option<&std::path::Path>,
    paused: bool,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let (connection, _) = match open_team_store(cli, database) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let updated_at = chrono::Utc::now().to_rfc3339();
    match set_local_team_paused(&connection, paused, &updated_at) {
        Ok(report) => write_team_report(
            cli,
            &report,
            &format!(
                "Team {} (generation {})\n  team_id: {}\n",
                if report.paused { "paused" } else { "resumed" },
                report.pause_generation,
                report.team_id
            ),
            stdout,
        ),
        Err(error) => write_domain_error(
            &DomainError::Storage {
                message: format!("Failed to update team posture: {error}"),
                repair: Some("ee team create --name \"<team>\" --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

fn write_incomplete_join(
    sync: &TeamJoinFirstSync,
    renderer: output::Renderer,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> ProcessExitCode {
    let reason = match sync.failure {
        Some(TeamJoinSyncFailure::Exchange) => "could not finish the exchange with the inviter",
        Some(TeamJoinSyncFailure::Metadata) => "could not verify the inviter's metadata",
        Some(TeamJoinSyncFailure::Storage) => "could not save the first sync",
        Some(TeamJoinSyncFailure::MoreEvents) => "more metadata remains to import",
        None => "first sync did not run",
    };
    let message = format!("Team join incomplete (phase {}), {reason}.", sync.phase);
    let resume = "ee team join --invite-stdin --workspace . --json";
    let repair = format!(
        "Make sure the inviter's responder is running. In the same workspace, retry {resume} with the original invite on stdin and the same --name and --database options."
    );
    let mode = super::ErrorRenderMode::from(renderer);
    if mode == super::ErrorRenderMode::Human {
        let _ = writeln!(stderr, "error: {message}\n\nNext:\n  {repair}");
    } else {
        let error = json!({
            "schema": crate::models::ERROR_SCHEMA_V2,
            "error": {
                "code": "team_join_incomplete", "severity": "medium",
                "message": message, "repair": repair, "repairKind": "actionable",
                "details": {
                    "phase": sync.phase, "firstSync": sync,
                    "retryable": true, "resumeCommand": resume
                }
            }
        });
        super::write_machine_error_payload(mode, &error, stdout);
    }
    ProcessExitCode::UnsatisfiedDegradedMode
}

/// Check unparsed team arguments before diagnostics or startup logging.
pub fn invite_in_arguments(args: &[std::ffi::OsString]) -> bool {
    args.iter().any(|arg| arg == "team")
        && args.iter().any(|arg| {
            let bytes = arg.as_encoded_bytes();
            bytes == b"--invite"
                || bytes.starts_with(b"--invite=")
                || bytes
                    .windows(crate::mesh::team::TEAM_INVITE_CODE_PREFIX.len())
                    .any(|window| window == crate::mesh::team::TEAM_INVITE_CODE_PREFIX.as_bytes())
        })
}

fn preview_team_join<W: Write, E: Write>(
    cli: &Cli,
    args: &TeamJoinArgs,
    invite: &crate::mesh::team::TeamInviteCodeV1,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode {
    let check = || -> Result<_, DomainError> {
        let invalid = || DomainError::Usage {
            message: "This invite has expired or lacks a usable locator or signing identity."
                .to_owned(),
            repair: Some("Ask the inviter for a fresh code.".to_owned()),
        };
        let expiry =
            chrono::DateTime::parse_from_rfc3339(&invite.expires_at).map_err(|_| invalid())?;
        let endpoint = crate::mesh::bootstrap_envelope::parse_live_peer_endpoint(
            &invite.endpoint,
            invite.hello_port,
        )
        .ok_or_else(invalid)?;
        if expiry <= chrono::Utc::now()
            || endpoint.port() == 0
            || invite.inviter_verifying_key.is_empty()
            || invite.origin_workspace_id.is_empty()
        {
            return Err(invalid());
        }
        let workspace = cli.resolve_workspace();
        let path = crate::core::config_surface::resolve_workspace_database_path_or_domain(
            &workspace,
            args.database.as_deref(),
        )?;
        let unavailable = || DomainError::Storage {
            message: "Local workspace or team tables are unavailable for preview.".to_owned(),
            repair: Some("ee doctor --workspace . --json".to_owned()),
        };
        let db = DbConnection::open_file_read_only(&path).map_err(|_| unavailable())?;
        let workspace_id = crate::mesh::foreground_cli::resolve_store_workspace_id(&db, &workspace)
            .map_err(|_| unavailable())?;
        db.get_workspace(&workspace_id)
            .map_err(|_| unavailable())?
            .ok_or_else(unavailable)?;
        db.get_team_join_attempt(&invite.invite_id)
            .map_err(|_| unavailable())?;
        drop(db);
        let loopback = endpoint.ip().is_loopback();
        if !loopback {
            let local = probe_local_tailscale_for_team();
            if !local.daemon_reachable
                || !local.authenticated
                || !local.peers.iter().any(|peer| {
                    peer.tailscale_ips
                        .iter()
                        .any(|ip| ip.parse::<std::net::IpAddr>() == Ok(endpoint.ip()))
                })
            {
                return Err(DomainError::Usage {
                    message: "Local Tailscale status cannot confirm the advertised peer address.".to_owned(),
                    repair: Some("Check the local tailnet connection and ask the inviter to confirm the route.".to_owned()),
                });
            }
        }
        Ok(loopback)
    };
    let loopback = match check() {
        Ok(local) => local,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let note = "The inviter was not contacted. Revocation, prior use, server-side expiry and authorization remain unverified.";
    write_team_report(
        cli,
        &json!({
            "dryRun": true, "localChecksPassed": true, "checksumValid": true,
            "route": if loopback { "loopback" } else { "tailnet" },
            "expiresAt": invite.expires_at, "serverContacted": false,
            "redeemed": false, "warning": note,
        }),
        &format!(
            "Local invite checks passed. Embedded expiry {}. {note}\n",
            invite.expires_at
        ),
        stdout,
    )
}

fn handle_team_join<W, E>(
    cli: &Cli,
    args: &TeamJoinArgs,
    stdout: &mut W,
    stderr: &mut E,
) -> ProcessExitCode
where
    W: Write,
    E: Write,
{
    let usage = |message: &str| DomainError::Usage {
        message: message.to_owned(),
        repair: Some("ee team join --invite-stdin --workspace .".to_owned()),
    };
    if ["EE_TEAM_INVITE", "EE_TEAM_INVITE_CODE", "EE_INVITE_CODE"]
        .iter()
        .any(|key| std::env::var_os(key).is_some())
    {
        return write_domain_error(
            &usage("Remove the invite from the environment and supply it on stdin."),
            cli.renderer(),
            stdout,
            stderr,
        );
    }
    if !args.invite_stdin && !std::io::stdin().is_terminal() {
        return write_domain_error(
            &usage("A noninteractive join requires --invite-stdin."),
            cli.renderer(),
            stdout,
            stderr,
        );
    }
    let invite_code = match read_private_line(crate::mesh::team::MAX_INVITE_CODE_BYTES, "Invite") {
        Ok(code) => zeroize::Zeroizing::new(code),
        Err(error) => return write_domain_error(&usage(&error), cli.renderer(), stdout, stderr),
    };
    let produced_at = chrono::Utc::now().to_rfc3339();
    let parsed = match crate::mesh::team::parse_team_invite_code(&invite_code) {
        Ok(invite) => invite,
        Err(_) => {
            return write_domain_error(
                &usage("Malformed invite or invalid checksum. Ask the inviter for a fresh code."),
                cli.renderer(),
                stdout,
                stderr,
            );
        }
    };
    if args.name.trim().is_empty() {
        return write_domain_error(
            &usage("Join needs a display name."),
            cli.renderer(),
            stdout,
            stderr,
        );
    }
    if args.dry_run {
        return preview_team_join(cli, args, &parsed, stdout, stderr);
    }
    drop(parsed);
    let (connection, workspace_id) = match open_team_store(cli, args.database.as_deref()) {
        Ok(opened) => opened,
        Err(error) => return write_domain_error(&error, cli.renderer(), stdout, stderr),
    };
    let workspace_path = cli.resolve_workspace();
    match join_team_with_code_on_store(
        &connection,
        &workspace_id,
        &invite_code,
        &args.name,
        &produced_at,
        std::time::Duration::from_secs(10),
        Some(&workspace_path),
    ) {
        Ok(report) if !report.first_sync.complete => {
            write_incomplete_join(&report.first_sync, cli.renderer(), stdout, stderr)
        }
        Ok(report) => {
            let human = format!(
                "Joined {}: {}\n  team_id: {}\n  origin_node_id: {}\n  phase: {}\n  first_sync: {} new events\nNext:\n  ee team status --workspace . --json\n  ee mesh hello-responder run --workspace . --json\n  ee mesh sync --once --workspace . --json\n",
                report.team.display_name,
                if report.joined { "ok" } else { "already local" },
                report.team.team_id,
                report.team.origin_node_id,
                report.first_sync.phase,
                report.first_sync.imported_events,
            );
            write_team_report(cli, &report, &human, stdout)
        }
        Err(_) => write_domain_error(
            &DomainError::Storage {
                message: "Could not confirm the team grant and local membership.".to_owned(),
                repair: Some("Check the invite and local store, then retry ee team join --invite-stdin --workspace .".to_owned()),
            },
            cli.renderer(),
            stdout,
            stderr,
        ),
    }
}

#[cfg(unix)]
struct StdinEchoGuard(rustix::termios::Termios);

#[cfg(unix)]
impl Drop for StdinEchoGuard {
    fn drop(&mut self) {
        // Discard any partial secret on cancellation, and restore even a
        // terminal whose echo was disabled before this command started.
        let _ = rustix::termios::tcsetattr(
            std::io::stdin(),
            rustix::termios::OptionalActions::Flush,
            &self.0,
        );
    }
}

fn read_bounded_line(
    mut reader: impl BufRead,
    limit: usize,
    label: &str,
) -> Result<String, String> {
    // Allow CRLF outside the payload budget. Never collect an unbounded
    // line or wait for EOF after a complete line on a still-open pipe.
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    let too_long = || format!("{label} exceeds the {limit}-byte input limit.");
    loop {
        let chunk = reader
            .fill_buf()
            .map_err(|_| format!("Could not read {label} from stdin."))?;
        if chunk.is_empty() {
            break;
        }
        let newline = chunk.iter().position(|&byte| byte == b'\n');
        let count = newline.unwrap_or(chunk.len());
        if count > limit.saturating_add(1).saturating_sub(bytes.len()) {
            return Err(too_long());
        }
        bytes.extend_from_slice(&chunk[..count]);
        reader.consume(count + usize::from(newline.is_some()));
        if newline.is_some() {
            if bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
            break;
        }
        if bytes.len() > limit && bytes.last() != Some(&b'\r') {
            return Err(too_long());
        }
    }
    if bytes.len() > limit {
        return Err(too_long());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| format!("{label} must be UTF-8."))?;
    if text.trim().is_empty() {
        return Err(format!("{label} cannot be empty."));
    }
    Ok(text.to_owned())
}

fn read_private_line(limit: usize, label: &str) -> Result<String, String> {
    let stdin = std::io::stdin();
    if !stdin.is_terminal() {
        return read_bounded_line(stdin.lock(), limit, label);
    }
    #[cfg(not(unix))]
    return Err(format!(
        "Use a pipe for {label}. Private terminal input is unavailable."
    ));
    #[cfg(unix)]
    {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        use rustix::termios::{LocalModes, OptionalActions, tcgetattr, tcsetattr};
        use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGTSTP};
        let mut signals =
            signal_hook::iterator::Signals::new([SIGINT, SIGTERM, SIGHUP, SIGQUIT, SIGTSTP])
                .map_err(|_| "Cannot protect terminal input during interruption.")?;
        let original = tcgetattr(&stdin).map_err(|_| "Cannot read terminal settings.")?;
        let mut private = original.clone();
        private
            .local_modes
            .remove(LocalModes::ECHO | LocalModes::ECHONL);
        private.local_modes.insert(LocalModes::ICANON);
        tcsetattr(&stdin, OptionalActions::Now, &private)
            .map_err(|_| "Cannot disable terminal echo.")?;
        let guard = StdinEchoGuard(original);
        let _ = writeln!(std::io::stderr(), "{label} (hidden)");
        let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
        let interval = Timespec {
            tv_sec: 0,
            tv_nsec: 100_000_000,
        };
        loop {
            if signals.pending().next().is_some() {
                return Err(format!("{label} input interrupted."));
            }
            match poll(&mut fds, Some(&interval)) {
                Ok(0) | Err(rustix::io::Errno::INTR) => continue,
                Ok(_) => break,
                Err(_) => return Err("Could not read the terminal.".to_owned()),
            }
        }
        let result = read_bounded_line(stdin.lock(), limit, label);
        drop(guard);
        result
    }
}

fn read_bounded_id_token_from_stdin() -> Result<String, String> {
    read_private_line(64 * 1024, "ID token").map(|value| value.trim().to_owned())
}

fn parse_stdin_sentinel(value: &str) -> Result<String, String> {
    if value == "-" {
        Ok(value.to_owned())
    } else {
        Err("pass '-' and provide sensitive token material on stdin".to_owned())
    }
}

fn open_team_store(
    cli: &Cli,
    database: Option<&std::path::Path>,
) -> Result<(DbConnection, String), DomainError> {
    let workspace_path = cli.resolve_workspace();
    let database_path = crate::core::config_surface::resolve_workspace_database_path_or_domain(
        &workspace_path,
        database,
    )?;
    if !database_path.exists() {
        return Err(DomainError::Storage {
            message: format!("Workspace store is missing at {}", database_path.display()),
            repair: Some("ee init --workspace .".to_owned()),
        });
    }
    let connection =
        DbConnection::open_file(&database_path).map_err(|error| DomainError::Storage {
            message: format!("Failed to open team database: {error}"),
            repair: Some("ee doctor --json".to_owned()),
        })?;
    let workspace_id =
        crate::mesh::foreground_cli::resolve_store_workspace_id(&connection, &workspace_path)
            .map_err(|error| DomainError::Storage {
                message: format!("Failed to resolve team workspace: {error}"),
                repair: Some("ee doctor --json".to_owned()),
            })?;
    Ok((connection, workspace_id))
}

const MEMBER_REACHABILITY_SELF: &str = "self";
const MEMBER_REACHABILITY_NEVER_SYNCED: &str = "never_synced";
const MEMBER_REACHABILITY_SYNCED: &str = "synced";
const MEMBER_REACHABILITY_SOFT_STALE: &str = "soft_stale";
const MEMBER_REACHABILITY_HARD_STALE: &str = "hard_stale";

#[derive(Clone, Debug, Eq, PartialEq)]
struct TeamMemberFreshness {
    last_seen_at: Option<String>,
    reachability: &'static str,
}

fn collect_team_member_freshness(
    connection: &DbConnection,
    members: &[TeamMemberRecord],
    as_of: chrono::DateTime<chrono::Utc>,
) -> Vec<TeamMemberFreshness> {
    let thresholds = MeshDriftThresholds::default();
    members
        .iter()
        .map(|member| {
            let last_seen_at = if member.is_self {
                None
            } else {
                latest_peer_last_seen(connection, &member.workspace_id, &member.origin_node_id)
            };
            TeamMemberFreshness {
                reachability: classify_team_member_reachability(
                    member.is_self,
                    last_seen_at.as_deref(),
                    as_of,
                    thresholds,
                ),
                last_seen_at,
            }
        })
        .collect()
}

fn latest_peer_last_seen(
    connection: &DbConnection,
    workspace_id: &str,
    origin_node_id: &str,
) -> Option<String> {
    let peers = connection.list_mesh_peers(workspace_id).ok()?;
    peers
        .into_iter()
        .filter(|peer| {
            peer.origin_node_id == origin_node_id && !peer.last_seen_at.trim().is_empty()
        })
        .max_by(|left, right| last_seen_ord(&left.last_seen_at, &right.last_seen_at))
        .map(|peer| peer.last_seen_at)
}

fn last_seen_ord(left: &str, right: &str) -> std::cmp::Ordering {
    match (parse_rfc3339_utc(left), parse_rfc3339_utc(right)) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => std::cmp::Ordering::Greater,
        (None, Some(_)) => std::cmp::Ordering::Less,
        (None, None) => left.cmp(right),
    }
}

fn classify_team_member_reachability(
    is_self: bool,
    last_seen_at: Option<&str>,
    as_of: chrono::DateTime<chrono::Utc>,
    thresholds: MeshDriftThresholds,
) -> &'static str {
    if is_self {
        return MEMBER_REACHABILITY_SELF;
    }
    let Some(seen) = last_seen_at.and_then(parse_rfc3339_utc) else {
        return MEMBER_REACHABILITY_NEVER_SYNCED;
    };
    let elapsed = as_of.signed_duration_since(seen).num_seconds();
    if elapsed < 0 {
        return MEMBER_REACHABILITY_SYNCED;
    }
    let elapsed = u64::try_from(elapsed).unwrap_or(u64::MAX);
    if elapsed >= thresholds.hard_stale_after_seconds {
        MEMBER_REACHABILITY_HARD_STALE
    } else if elapsed >= thresholds.soft_stale_after_seconds {
        MEMBER_REACHABILITY_SOFT_STALE
    } else {
        MEMBER_REACHABILITY_SYNCED
    }
}

fn parse_rfc3339_utc(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|stamp| stamp.with_timezone(&chrono::Utc))
}

fn render_team_status_human(
    report: &TeamStatusReport,
    freshness: &[TeamMemberFreshness],
    as_of: chrono::DateTime<chrono::Utc>,
) -> String {
    if report.teams.is_empty() {
        return "No local team genesis recorded.\nNext:\n  ee team create --name \"<team>\" --workspace . --json\n"
            .to_owned();
    }
    let mut lines = vec![format!("Teams: {}", report.team_count)];
    for team in &report.teams {
        lines.push(format!(
            "  {} ({}) port {} genesis {}",
            team.display_name, team.team_id, team.hello_port, team.genesis_event_id
        ));
    }
    if !report.members.is_empty() {
        lines.push(format!("Members: {}", report.members.len()));
        for (member, fresh) in report.members.iter().zip(freshness.iter()) {
            let role = if member.is_self { "self" } else { "peer" };
            let mut line = format!(
                "  {} ({}) {} {}",
                member.display_name, member.member_id, member.bound_via, role
            );
            if let Some(label) = human_member_freshness_label(
                fresh.reachability,
                fresh.last_seen_at.as_deref(),
                as_of,
            ) {
                line.push_str(" · ");
                line.push_str(&label);
            }
            lines.push(line);
        }
    }
    if !report.nodes.is_empty() {
        lines.push(format!("Nodes: {}", report.nodes.len()));
        for node in &report.nodes {
            lines.push(format!(
                "  {} gen {} {}",
                node.node_id, node.signing_key_generation, node.state
            ));
        }
    }
    lines.join("\n") + "\n"
}

fn human_member_freshness_label(
    reachability: &str,
    last_seen_at: Option<&str>,
    as_of: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    match reachability {
        MEMBER_REACHABILITY_SELF => None,
        MEMBER_REACHABILITY_NEVER_SYNCED => Some("never synced".to_owned()),
        MEMBER_REACHABILITY_SYNCED => Some(format!(
            "synced {} ago",
            human_age_since(last_seen_at, as_of)
        )),
        MEMBER_REACHABILITY_SOFT_STALE => {
            Some(format!("stale {}", human_age_since(last_seen_at, as_of)))
        }
        MEMBER_REACHABILITY_HARD_STALE => Some(format!(
            "unreachable {}",
            human_age_since(last_seen_at, as_of)
        )),
        _ => None,
    }
}

fn human_age_since(last_seen_at: Option<&str>, as_of: chrono::DateTime<chrono::Utc>) -> String {
    let Some(seen) = last_seen_at.and_then(parse_rfc3339_utc) else {
        return "unknown".to_owned();
    };
    let elapsed = as_of.signed_duration_since(seen).num_seconds().max(0);
    let elapsed = u64::try_from(elapsed).unwrap_or(0);
    if elapsed < 60 {
        format!("{elapsed}s")
    } else if elapsed < 3_600 {
        format!("{}m", elapsed / 60)
    } else if elapsed < 86_400 {
        format!("{}h", elapsed / 3_600)
    } else {
        format!("{}d", elapsed / 86_400)
    }
}

fn inject_team_member_freshness(
    report: &TeamStatusReport,
    freshness: &[TeamMemberFreshness],
) -> Result<serde_json::Value, serde_json::Error> {
    let mut data = serde_json::to_value(report)?;
    let Some(members) = data
        .get_mut("members")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return Ok(data);
    };
    for (member, fresh) in members.iter_mut().zip(freshness.iter()) {
        let Some(object) = member.as_object_mut() else {
            continue;
        };
        if let Some(last_seen_at) = fresh.last_seen_at.as_deref() {
            object.insert("lastSeenAt".to_owned(), json!(last_seen_at));
        }
        object.insert("reachability".to_owned(), json!(fresh.reachability));
    }
    Ok(data)
}

fn write_team_report<W, T>(
    cli: &Cli,
    report: &T,
    human_output: &str,
    stdout: &mut W,
) -> ProcessExitCode
where
    W: Write,
    T: serde::Serialize,
{
    write_team_report_with_degraded(cli, report, human_output, &[], stdout)
}

/// Bind the external result to the parsed command. Status, mesh sync and
/// credential reports are shared internally by several distinct leaves.
pub(super) fn write_team_report_with_degraded<W: Write, T: serde::Serialize>(
    cli: &Cli,
    report: &T,
    human_output: &str,
    degraded: &[serde_json::Value],
    stdout: &mut W,
) -> ProcessExitCode {
    let renderer = cli.renderer();
    if matches!(
        renderer,
        output::Renderer::Human | output::Renderer::Markdown
    ) {
        return write_stdout(stdout, human_output);
    }
    let mut data = match serde_json::to_value(report) {
        Ok(serde_json::Value::Object(data)) => data,
        _ => {
            let error = DomainError::Storage {
                message: "Failed to serialize the team result as an object.".to_owned(),
                repair: Some("Report the failing team command and ee version.".to_owned()),
            };
            let message = output::error_response_json(&error);
            let rendered = if matches!(renderer, output::Renderer::Toon) {
                output::render_toon_from_json(&message)
            } else {
                message
            };
            let exit = write_stdout(stdout, &(rendered + "\n"));
            return if exit == ProcessExitCode::Success {
                error.exit_code()
            } else {
                exit
            };
        }
    };
    let mut command = super::NormalizedInvocation::extract_command_path(cli);
    if command == "team steward run-once" {
        command = "team steward once".to_owned();
    }
    let schema = format!("ee.{}.v1", command.replace(' ', ".").replace('-', "_"));
    let variant = match command.as_str() {
        "team idp device" if data.contains_key("curlExitCode") => Some("poll"),
        "team idp device" => Some("plan"),
        "team steward once" if data.contains_key("supervisor") => Some("sync"),
        "team steward once" => Some("skipped"),
        "team revoke" if data.contains_key("allBeforeFloor") => Some("before_floor"),
        "team revoke" => Some("invite"),
        _ => None,
    };
    if let Some(variant) = variant {
        data.insert("variant".to_owned(), variant.into());
    }
    data.insert("schema".to_owned(), schema.into());
    data.insert("command".to_owned(), command.into());
    let rendered = if matches!(renderer, output::Renderer::Toon) {
        output::render_toon_from_json(&serde_json::Value::Object(data).to_string())
    } else {
        json!({
            "schema": crate::models::RESPONSE_SCHEMA_V2,
            "success": true,
            "data": data,
            "degraded": degraded,
        })
        .to_string()
    };
    write_stdout(stdout, &(rendered + "\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{
        CreateWorkspaceInput, DbConnection, InsertTeamMemberInput, UpsertMeshPeerInput,
    };
    use crate::mesh::team::create_local_team;

    fn open_db() -> DbConnection {
        let connection = DbConnection::open_memory().expect("open");
        connection.migrate().expect("migrate");
        connection
    }

    #[test]
    fn private_input_is_one_bounded_line_even_when_split_across_buffers() {
        let mut input = std::io::BufReader::with_capacity(1, &b"1234\r\nnext"[..]);
        assert_eq!(read_bounded_line(&mut input, 4, "test").unwrap(), "1234");
        assert_eq!(read_bounded_line(input, 4, "test").unwrap(), "next");
        for bad in ["", "\n", " \r\n", "12345", "12345\n", "1234\r"] {
            assert!(read_bounded_line(bad.as_bytes(), 4, "test").is_err());
        }
        assert!(read_bounded_line(&b"\xff\n"[..], 4, "test").is_err());
        let limit = crate::mesh::team::MAX_INVITE_CODE_BYTES;
        let exact = "x".repeat(limit);
        assert_eq!(
            read_bounded_line(exact.as_bytes(), limit, "test").unwrap(),
            exact
        );
        let too_long = format!("{exact}x");
        assert!(read_bounded_line(too_long.as_bytes(), limit, "test").is_err());
    }

    #[test]
    fn invite_ttl_is_positive_bounded_and_incompatible_with_resume() {
        assert_eq!(parse_invite_ttl("72h"), Ok(DEFAULT_INVITE_TTL_SECS));
        assert_eq!(parse_invite_ttl("3d"), Ok(259200));
        assert_eq!(parse_invite_ttl("30m"), Ok(1800));
        assert_eq!(parse_invite_ttl("1s"), Ok(1));
        assert_eq!(parse_invite_ttl("4294967295s"), Ok(u32::MAX));
        let invalid = [
            "",
            "1",
            "s",
            "+1s",
            "-2h",
            "0d",
            "1.5m",
            "4294967296s",
            "50000d",
        ];
        for bad in invalid {
            assert!(parse_invite_ttl(bad).is_err());
        }
        for extra in [
            "--ttl=1s",
            "--endpoint=127.0.0.1",
            "--no-wait",
            "--for=label",
        ] {
            assert!(TeamInviteArgs::try_parse_from(["invite", "--resume", "id", extra]).is_err());
        }
        assert!(TeamInviteArgs::try_parse_from(["invite", "--wait", "--no-wait"]).is_err());
    }

    #[test]
    fn invite_argv_diagnostics_never_render_the_supplied_material() {
        for attempt in [
            vec!["--invite", "private-sentinel"],
            vec!["--invite=private-sentinel"],
            vec!["--name=eeteam1-private-sentinel"],
            vec!["--bad-flag", "eeteam1-private-sentinel"],
        ] {
            let args = ["ee", "team", "join", "--json"]
                .into_iter()
                .chain(attempt)
                .map(std::ffi::OsString::from);
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = crate::cli::run(args, &mut out, &mut err);
            assert_eq!(code, ProcessExitCode::Usage);
            assert!(err.is_empty());
            let message = String::from_utf8(out).unwrap();
            assert!(message.contains("--invite-stdin"));
            assert!(!message.contains("private-sentinel"));
        }
    }

    #[test]
    fn incomplete_join_is_retryable_and_never_uses_the_success_stream_for_prose() {
        let sync = TeamJoinFirstSync {
            failure: Some(TeamJoinSyncFailure::Exchange),
            ..TeamJoinFirstSync::incomplete()
        };
        for renderer in [
            output::Renderer::Json,
            output::Renderer::Toon,
            output::Renderer::Human,
        ] {
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = write_incomplete_join(&sync, renderer, &mut out, &mut err);
            assert_eq!(code, ProcessExitCode::UnsatisfiedDegradedMode);
            let human = renderer == output::Renderer::Human;
            assert_eq!(out.is_empty(), human);
            assert_eq!(err.is_empty(), !human);
            let text = String::from_utf8(if human { err } else { out }).expect("utf8");
            assert!(text.contains("granted") && text.contains("--invite-stdin"));
            assert!(!text.contains("Joined ") && !text.contains("--invite "));
            if renderer == output::Renderer::Json {
                let value: serde_json::Value = serde_json::from_str(&text).expect("JSON");
                assert_eq!(value["schema"], "ee.error.v2");
                assert_eq!(value["error"]["code"], "team_join_incomplete");
                let details = &value["error"]["details"];
                assert_eq!(details["retryable"], true);
                assert_eq!(details["firstSync"]["complete"], false);
                assert_eq!(details["firstSync"]["failure"], "exchange");
            }
        }
    }

    #[test]
    fn team_result_registry_matches_every_executable_clap_leaf() -> Result<(), String> {
        use clap::CommandFactory;
        use std::collections::BTreeSet;

        fn collect(command: &clap::Command, path: String, leaves: &mut BTreeSet<String>) {
            if !command.has_subcommands() {
                leaves.insert(path);
                return;
            }
            for sub in command
                .get_subcommands()
                .filter(|sub| sub.get_name() != "help")
            {
                collect(sub, format!("{path} {}", sub.get_name()), leaves);
            }
        }
        let parser = Cli::command();
        let mut leaves = BTreeSet::new();
        collect(
            parser
                .find_subcommand("team")
                .ok_or("team parser missing")?,
            "team".to_owned(),
            &mut leaves,
        );
        let mut registered = BTreeSet::new();
        for entry in output::public_schemas()
            .iter()
            .filter(|entry| entry.category == "team")
        {
            let doc: serde_json::Value =
                serde_json::from_str(&output::render_schema_export_json(Some(entry.id)))
                    .map_err(|error| error.to_string())?;
            let command = doc
                .pointer("/properties/command/const")
                .and_then(serde_json::Value::as_str)
                .ok_or("command identity missing")?;
            assert_eq!(doc["title"], entry.id);
            assert_eq!(doc["properties"]["schema"]["const"], entry.id);
            assert_eq!(
                entry.id,
                format!("ee.{}.v1", command.replace(' ', ".").replace('-', "_"))
            );
            assert!(
                doc["allOf"][0].is_object(),
                "missing payload shape for {command}"
            );
            assert!(registered.insert(command.to_owned()), "duplicate {command}");
        }
        assert_eq!(registered, leaves);
        Ok(())
    }

    #[test]
    fn team_variant_keeps_the_leaf_and_degradation_evidence() -> Result<(), String> {
        let cli = Cli::try_parse_from(["ee", "--json", "team", "steward", "run-once"])
            .map_err(|error| error.to_string())?;
        let degraded = [json!({"code": "no_peers", "message": "No peers contacted"})];
        for (report, variant) in [
            (json!({"command":"mesh sync","supervisor":{}}), "sync"),
            (json!({"ranSync":false}), "skipped"),
        ] {
            let mut stdout = Vec::new();
            assert_eq!(
                write_team_report_with_degraded(&cli, &report, "", &degraded, &mut stdout),
                ProcessExitCode::Success
            );
            let result: serde_json::Value =
                serde_json::from_slice(&stdout).map_err(|error| error.to_string())?;
            assert_eq!(result["data"]["schema"], "ee.team.steward.once.v1");
            assert_eq!(result["data"]["command"], "team steward once");
            assert_eq!(result["data"]["variant"], variant);
            assert_eq!(result["degraded"], json!(degraded));
        }
        Ok(())
    }

    #[test]
    fn shared_status_payload_identifies_the_requested_team_leaf() -> Result<(), String> {
        let connection = open_db();
        let report = local_team_status(&connection).map_err(|error| error.to_string())?;
        for (path, id) in [
            ("team status", "ee.team.status.v1"),
            ("team members list", "ee.team.members.list.v1"),
        ] {
            let cli =
                Cli::try_parse_from(["ee", "--json"].into_iter().chain(path.split_whitespace()))
                    .map_err(|error| error.to_string())?;
            let mut stdout = Vec::new();
            assert_eq!(
                write_team_report(&cli, &report, "", &mut stdout),
                ProcessExitCode::Success
            );
            let value: serde_json::Value =
                serde_json::from_slice(&stdout).map_err(|error| error.to_string())?;
            assert_eq!(value["data"]["schema"], id);
            assert_eq!(value["data"]["command"], path);
            assert!(value["data"]["members"].is_array());
            assert_eq!(value["data"]["teamCount"], 0);
            assert_eq!(value["degraded"], json!([]));
        }
        Ok(())
    }

    #[test]
    fn share_bodies_confirm_requires_bounded_stdin_bearer() {
        assert!(
            TeamShareBodiesArgs::try_parse_from(["bodies", "--confirm"]).is_err(),
            "confirmation without an approval bearer must fail during CLI parsing",
        );
        assert!(
            TeamShareBodiesArgs::try_parse_from(["bodies", "--confirm", "--token", "eeap1_test",])
                .is_err(),
            "argv bearer material must be rejected",
        );
        assert!(
            TeamShareBodiesArgs::try_parse_from(["bodies", "--confirm", "--token-stdin",]).is_ok(),
            "stdin is the supported bearer source for robot confirmation",
        );
        assert!(
            TeamShareBodiesArgs::try_parse_from(["bodies", "--issue-token", "--confirm"]).is_err(),
            "token issuance and confirmation must remain separate commands",
        );
    }

    #[test]
    fn team_idp_attest_requires_pinned_discovery_and_rejects_caller_jwks() {
        let missing = TeamIdpAttestArgs::try_parse_from(["team-idp-attest", "--id-token", "-"])
            .expect_err("missing pinned discovery must be rejected");
        assert_eq!(
            missing.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );

        TeamIdpAttestArgs::try_parse_from([
            "team-idp-attest",
            "--id-token",
            "-",
            "--discovery-json",
            "issuer.discovery.json",
        ])
        .expect("pinned discovery source");

        let argv_token = TeamIdpAttestArgs::try_parse_from([
            "team-idp-attest",
            "--id-token",
            "header.claims.signature",
            "--discovery-json",
            "issuer.discovery.json",
        ])
        .expect_err("ID-token bearer in argv must be rejected");
        assert_eq!(argv_token.kind(), clap::error::ErrorKind::ValueValidation);

        let caller_jwks = TeamIdpAttestArgs::try_parse_from([
            "team-idp-attest",
            "--id-token",
            "-",
            "--discovery-json",
            "issuer.discovery.json",
            "--jwks-json",
            "issuer.jwks.json",
        ])
        .expect_err("caller-selected JWKS must be rejected");
        assert_eq!(caller_jwks.kind(), clap::error::ErrorKind::UnknownArgument);
    }

    #[test]
    fn classify_self_and_age_windows() {
        let as_of = parse_rfc3339_utc("2026-08-13T01:00:00Z").expect("as_of");
        let thresholds = MeshDriftThresholds::default();
        assert_eq!(
            classify_team_member_reachability(
                true,
                Some("2026-08-13T00:00:00Z"),
                as_of,
                thresholds
            ),
            MEMBER_REACHABILITY_SELF
        );
        assert_eq!(
            classify_team_member_reachability(false, None, as_of, thresholds),
            MEMBER_REACHABILITY_NEVER_SYNCED
        );
        assert_eq!(
            classify_team_member_reachability(
                false,
                Some("2026-08-13T00:59:00Z"),
                as_of,
                thresholds
            ),
            MEMBER_REACHABILITY_SYNCED
        );
        assert_eq!(
            classify_team_member_reachability(
                false,
                Some("2026-08-13T00:50:00Z"),
                as_of,
                thresholds
            ),
            MEMBER_REACHABILITY_SOFT_STALE
        );
        assert_eq!(
            classify_team_member_reachability(
                false,
                Some("2026-08-12T23:00:00Z"),
                as_of,
                thresholds
            ),
            MEMBER_REACHABILITY_HARD_STALE
        );
        assert_eq!(
            human_member_freshness_label(
                MEMBER_REACHABILITY_HARD_STALE,
                Some("2026-08-10T01:00:00Z"),
                as_of
            )
            .as_deref(),
            Some("unreachable 3d")
        );
        assert_eq!(
            human_member_freshness_label(
                MEMBER_REACHABILITY_SYNCED,
                Some("2026-08-13T00:56:00Z"),
                as_of
            )
            .as_deref(),
            Some("synced 4m ago")
        );
    }

    #[test]
    fn team_status_human_names_peer_sync_freshness() {
        let connection = open_db();
        connection
            .insert_workspace(
                "wsp_statusfresh000000000000001",
                &CreateWorkspaceInput {
                    path: "/tmp/ee-team-status-fresh".to_owned(),
                    name: Some("status-fresh".to_owned()),
                },
            )
            .expect("workspace");
        let created = create_local_team(
            &connection,
            "wsp_statusfresh000000000000001",
            "Analysts",
            "2026-08-13T00:00:00Z",
        )
        .expect("create");
        connection
            .insert_team_member(&InsertTeamMemberInput {
                member_id: "mbr_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
                team_id: created.team.team_id.clone(),
                workspace_id: "wsp_statusfresh000000000000001".to_owned(),
                display_name: "Priya".to_owned(),
                state: "active".to_owned(),
                is_self: false,
                origin_node_id: "node_priya00000000000000000001".to_owned(),
                bound_via: "invite_ceremony".to_owned(),
                joined_at: "2026-08-13T00:56:00Z".to_owned(),
            })
            .expect("priya");
        connection
            .upsert_mesh_peer(&UpsertMeshPeerInput {
                workspace_id: "wsp_statusfresh000000000000001".to_owned(),
                peer_id: "peer_priyafresh000000000000001".to_owned(),
                origin_node_id: "node_priya00000000000000000001".to_owned(),
                display_name: Some("Priya".to_owned()),
                policy_summary_json: None,
                enabled: true,
                last_seen_at: Some("2026-08-13T00:56:00Z".to_owned()),
            })
            .expect("priya peer");
        connection
            .insert_team_member(&InsertTeamMemberInput {
                member_id: "mbr_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
                team_id: created.team.team_id.clone(),
                workspace_id: "wsp_statusfresh000000000000001".to_owned(),
                display_name: "Marcus".to_owned(),
                state: "active".to_owned(),
                is_self: false,
                origin_node_id: "node_marcus0000000000000000001".to_owned(),
                bound_via: "invite_ceremony".to_owned(),
                joined_at: "2026-08-13T00:00:00Z".to_owned(),
            })
            .expect("marcus");
        connection
            .upsert_mesh_peer(&UpsertMeshPeerInput {
                workspace_id: "wsp_statusfresh000000000000001".to_owned(),
                peer_id: "peer_stalehana0000000000000001".to_owned(),
                origin_node_id: "node_hanaold000000000000000001".to_owned(),
                display_name: Some("Hana-laptop".to_owned()),
                policy_summary_json: None,
                enabled: true,
                last_seen_at: Some("2026-08-10T01:00:00Z".to_owned()),
            })
            .expect("unused peer");

        let report = local_team_status(&connection).expect("status");
        let as_of = parse_rfc3339_utc("2026-08-13T01:00:00Z").expect("as_of");
        let freshness = collect_team_member_freshness(&connection, &report.members, as_of);
        let human = render_team_status_human(&report, &freshness, as_of);
        let data = inject_team_member_freshness(&report, &freshness).expect("json");

        let self_member = report.members.iter().find(|m| m.is_self).expect("self");
        let priya = report
            .members
            .iter()
            .find(|m| m.display_name == "Priya")
            .expect("priya");
        let marcus = report
            .members
            .iter()
            .find(|m| m.display_name == "Marcus")
            .expect("marcus");
        let by_id = |id: &str| {
            freshness
                .iter()
                .zip(report.members.iter())
                .find(|(_, member)| member.member_id == id)
                .map(|(fresh, _)| fresh)
                .expect("fresh")
        };

        assert_eq!(
            by_id(&self_member.member_id).reachability,
            MEMBER_REACHABILITY_SELF
        );
        assert_eq!(
            by_id(&priya.member_id).reachability,
            MEMBER_REACHABILITY_SYNCED
        );
        assert_eq!(
            by_id(&priya.member_id).last_seen_at.as_deref(),
            Some("2026-08-13T00:56:00Z")
        );
        assert_eq!(
            by_id(&marcus.member_id).reachability,
            MEMBER_REACHABILITY_NEVER_SYNCED
        );
        assert!(
            human.contains("Priya") && human.contains("synced 4m ago"),
            "human must name Priya's last sync: {human}"
        );
        assert!(
            human.contains("Marcus") && human.contains("never synced"),
            "human must say Marcus never synced: {human}"
        );
        assert!(
            !human.contains("unreachable"),
            "an unused old peer must not label the local operator unreachable: {human}"
        );

        let members = data["members"].as_array().expect("members");
        let priya_json = members
            .iter()
            .find(|row| row["displayName"] == "Priya")
            .expect("priya json");
        assert_eq!(priya_json["reachability"], "synced");
        assert_eq!(priya_json["lastSeenAt"], "2026-08-13T00:56:00Z");
        let marcus_json = members
            .iter()
            .find(|row| row["displayName"] == "Marcus")
            .expect("marcus json");
        assert_eq!(marcus_json["reachability"], "never_synced");
        assert!(marcus_json.get("lastSeenAt").is_none());
    }
}
