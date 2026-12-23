//! `enoiko nextcloud …`: move accounts over from a Nextcloud installation.
//!
//! One account at a time, each with its own data, so the first can be tried
//! out while the others stay on Nextcloud. Nextcloud is only read. Shares
//! and other state between accounts are a separate, last step.
//!
//! Decision: `inplace/docs/decisions/importer-runs-per-account.md`; how to
//! run it: `inplace/docs/playbooks/import-from-nextcloud.md`.

mod account;
// Also read by the provisioning API (`cloud/users` `quota`).
pub(crate) use account::parse_quota;
mod activity;
mod admin_settings;
mod albums;
mod comments;
mod favorites;
mod files;
mod flow;
mod icrypto;
mod locks;
mod oauth;
mod phones;
mod php_config;
mod pim;
mod profile;
mod reminders;
mod report;
mod settings;
mod shares;
mod source;
mod sso;
mod store;
mod tags;
mod target;
mod theming;
mod two_factor;

use std::path::PathBuf;

use clap::{Args, Subcommand};

use source::{Arg, Overrides, Source};
use target::Target;

#[derive(Subcommand)]
pub enum Action {
    /// List Nextcloud's accounts and whether each can be imported. Reads
    /// Nextcloud only; needs no Enoiko database.
    Check {
        #[command(flatten)]
        from: From,
    },
    /// Import accounts with their own data: sign-in, app passwords, files,
    /// trash, favourites, comments, activities, online status, calendars,
    /// tasks and contacts.
    ///
    /// An account is switched on only when everything arrived. After an
    /// interrupted or failed run, run the same command again.
    Import {
        #[command(flatten)]
        from: From,
        /// The account's Nextcloud user id, spelled as in Nextcloud.
        /// May be given several times.
        #[arg(long = "user", required_unless_present = "all")]
        users: Vec<String>,
        /// Every account that is not imported yet.
        #[arg(long, conflicts_with = "users")]
        all: bool,
        /// Import already imported accounts again, to bring what changed in
        /// Nextcloud since. DELETES each Enoiko account first, with everything
        /// changed in it. With --all it leaves out accounts that were used in
        /// Enoiko since their import; name those with --user.
        #[arg(long)]
        replace: bool,
        /// Show what would be imported; writes nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// The last step, after the accounts: groups, shares, public links,
    /// shared calendars and address books.
    ///
    /// Between accounts that are imported; run it again when more are. What
    /// it imported once it leaves alone.
    Shares {
        #[command(flatten)]
        from: From,
    },
    /// Show which accounts have been imported.
    Status {
        /// Print one account's full report.
        #[arg(long)]
        user: Option<String>,
    },
}

#[derive(Args)]
pub struct From {
    /// Nextcloud's config/config.php.
    #[arg(long, value_name = "FILE")]
    config: PathBuf,
    /// Nextcloud's data directory, if it is not where config.php says.
    #[arg(long, value_name = "DIR")]
    data_dir: Option<PathBuf>,
}

/// The database URL, if it is not the one config.php describes. An
/// environment variable because it contains a password.
const DB_URL_VAR: &str = "ENOIKO_NEXTCLOUD_DB_URL";

impl From {
    async fn open(self) -> Result<Source, String> {
        Source::open(
            &self.config,
            Overrides {
                db_url: std::env::var(DB_URL_VAR).ok().filter(|u| !u.is_empty()),
                data_dir: self.data_dir,
            },
        )
        .await
    }
}

/// Exit codes: 0 done, 1 something failed, 2 refused before starting.
pub async fn run(action: Action) -> u8 {
    // The CLI's own runtime has one thread. Hashing and copying whole
    // accounts wants all of them, and a runtime cannot start inside another
    // on the same thread.
    let work = move || {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("failed to build the importer's runtime")
            .block_on(dispatch(action))
    };
    let result = tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|e| Err(format!("the importer crashed: {e}")));
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("nextcloud: {e}");
            2
        }
    }
}

async fn dispatch(action: Action) -> Result<u8, String> {
    match action {
        Action::Check { from } => check(&from.open().await?).await,
        Action::Import {
            from,
            users,
            all,
            replace,
            dry_run,
        } => {
            let src = from.open().await?;
            if dry_run {
                let users = if all {
                    account::uids(&src).await?
                } else {
                    users
                };
                return preview(&src, &users).await;
            }
            import(&src, users, all, replace).await
        }
        Action::Shares { from } => {
            let src = from.open().await?;
            let dst = Target::open().await?;
            remember_instance(&src, &dst).await?;
            sso::remember(&src, &dst).await?;
            let code = shares::import(&src, &dst).await?;
            let db = |e: sqlx::Error| format!("Enoiko database: {e}");
            dst.settle(dst.pool.begin().await.map_err(db)?)
                .await
                .map_err(db)?;
            Ok(code)
        }
        Action::Status { user } => status(user).await,
    }
}

async fn check(src: &Source) -> Result<u8, String> {
    println!(
        "Nextcloud {}, instance id {}, data in {}",
        src.version,
        src.instance_id,
        src.data_dir.display()
    );
    let uids = account::uids(src).await?;
    preview(src, &uids).await
}

/// One line per account: size and whether it can come over.
async fn preview(src: &Source, uids: &[String]) -> Result<u8, String> {
    let mut refused = 0u8;
    for uid in uids {
        let acc = account::load(src, uid).await?;
        let sum = src
            .rows(
                "SELECT COUNT(*) AS n, int(SUM(f.size)) AS bytes FROM {filecache} f \
                 JOIN {storages} s ON s.numeric_id = f.storage \
                 JOIN {mimetypes} m ON m.id = f.mimetype \
                 WHERE s.id = ? AND m.mimetype <> 'httpd/unix-directory' AND f.path LIKE 'files/%'",
                &[Arg::S(&src.storage_key(uid))],
            )
            .await?;
        let (n, bytes) = sum.first().map_or((0, 0), |r| (r.int("n"), r.int("bytes")));
        let state = match account::refusal(&acc) {
            Some(why) => {
                refused = 1;
                format!("CANNOT be imported: {why}")
            }
            None if !acc.enabled => "ready (disabled in Nextcloud, stays disabled)".into(),
            None => "ready".into(),
        };
        println!("{uid}: {n} files, {} MiB: {state}", bytes.max(0) >> 20);
    }
    Ok(refused)
}

async fn import(
    src: &Source,
    mut users: Vec<String>,
    all: bool,
    replace: bool,
) -> Result<u8, String> {
    let dst = Target::open().await?;
    remember_instance(src, &dst).await?;
    oauth::clients(src, &dst).await?;
    sso::remember(src, &dst).await?;
    shares::reserve_numbers(src, &dst).await?;
    if let Some(notes) = theming::import(src, &dst).await? {
        println!("name, colours and logo of the instance: taken over");
        report::list("note", &notes);
    }
    if let Some(n) = admin_settings::import(src, &dst).await?
        && n > 0
    {
        println!("{n} settings of the administrator for sharing: taken over");
    }
    let mut failed = 0u8;
    if all {
        let done = account::done(&dst).await?;
        users = account::uids(src).await?;
        for uid in done.keys().filter(|u| !users.contains(u)) {
            println!(
                "{uid}: no longer in Nextcloud; its Enoiko account stays until you delete it there"
            );
        }
        users.retain(|uid| match done.get(uid) {
            None => true,
            Some(_) if !replace => false,
            Some(used) => {
                if *used {
                    failed = 1;
                    println!(
                        "{uid}: LEFT OUT, it was used in Enoiko since its import; to import it \
                         again and lose what changed in Enoiko, name it with --user"
                    );
                }
                !*used
            }
        });
    }
    for uid in &users {
        println!("{uid}: importing");
        match account::import(src, &dst, uid, replace).await {
            Ok(rep) => {
                rep.print();
                if rep.problems.is_empty() {
                    println!("{uid}: done");
                } else {
                    failed = 1;
                    println!(
                        "{uid}: INCOMPLETE, the account stays switched off; \
                         fix the problems and run the same command again"
                    );
                }
            }
            Err(e) => {
                failed = 1;
                println!("{uid}: FAILED: {e}");
            }
        }
    }
    let rules = flow::import(src, &dst, flow::Owner::Everyone, None).await?;
    if rules.rules > 0 {
        println!("{} rules for tags that count for everybody", rules.rules);
    }
    report::list("note", &rules.notes);
    Ok(failed)
}

/// Everything in one Enoiko database comes from one Nextcloud, and the
/// server must present that Nextcloud's instance id: it is part of the id
/// (`oc:id`) by which clients recognise every file.
async fn remember_instance(src: &Source, dst: &Target) -> Result<(), String> {
    let db = |e: sqlx::Error| format!("Enoiko database: {e}");
    if dst.config.nextcloud.instance_id != src.instance_id {
        return Err(format!(
            "set OXICLOUD_NEXTCLOUD_INSTANCE_ID={} for the Enoiko server and this command: \
             clients recognise their files by it and would download everything again",
            src.instance_id
        ));
    }
    sqlx::query(
        "INSERT INTO inplace.nc_instance (instance_id, secret) VALUES ($1, $2)
         ON CONFLICT DO NOTHING",
    )
    .bind(&src.instance_id)
    .bind(&src.secret)
    .execute(dst.pool.as_ref())
    .await
    .map_err(db)?;
    let (id, secret): (String, String) =
        sqlx::query_as("SELECT instance_id, secret FROM inplace.nc_instance")
            .fetch_one(dst.pool.as_ref())
            .await
            .map_err(db)?;
    if id != src.instance_id || secret != src.secret {
        return Err(format!(
            "this Enoiko database already holds accounts of another Nextcloud (instance {id})"
        ));
    }
    Ok(())
}

async fn status(user: Option<String>) -> Result<u8, String> {
    let dst = Target::open().await?;
    let rows: Vec<(String, String, Option<serde_json::Value>)> = sqlx::query_as(
        "SELECT nc_uid, state, report FROM inplace.nc_imports
          WHERE $1::text IS NULL OR nc_uid = $1 ORDER BY LOWER(nc_uid)",
    )
    .bind(&user)
    .fetch_all(dst.pool.as_ref())
    .await
    .map_err(|e| format!("Enoiko database: {e}"))?;
    if rows.is_empty() {
        println!("nothing imported yet");
    }
    for (uid, state, report) in rows {
        let state = match (state.as_str(), &report) {
            ("done", _) => "imported",
            (_, Some(_)) => "INCOMPLETE",
            _ => "interrupted, or still running",
        };
        println!("{uid}: {state}");
        if user.is_some()
            && let Some(r) = report
        {
            println!("{}", serde_json::to_string_pretty(&r).unwrap_or_default());
        }
    }
    Ok(0)
}
