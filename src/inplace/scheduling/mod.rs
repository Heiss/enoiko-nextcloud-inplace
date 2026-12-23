//! Invitations: who else an event concerns is told by the server, as on
//! Nextcloud ([decision](../../../inplace/docs/decisions/nc-invitations.md)).
//!
//! Calendar programs leave it to the server when it says that it schedules
//! (`calendar-auto-schedule`, RFC 6638), and Nextcloud does. So a change
//! that comes in over `/remote.php/dav/calendars/` is compared with what was
//! there ([`itip`]); accounts of this server get it into their calendar,
//! everybody gets a mail ([`mail`]), whose links take the answer of those
//! without an account ([`links`]).

mod freebusy;
pub(in crate::inplace) mod ics;
mod itip;
pub mod links;
mod mail;

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock};

use axum::extract::{RawPathParams, Request, State};
use axum::http::header;
use axum::middleware::Next;
use axum::response::Response;
use chrono::Utc;
use sqlx::PgPool;
use tokio::sync::{Mutex, MutexGuard};
use uuid::Uuid;

pub use freebusy::outbox;
pub use mail::{Invitation, by_smtp};

use self::ics::Part;
use self::itip::{Message, Method};
use super::dav::{calendars, names};
use crate::application::dtos::calendar_dto::CreateEventICalDto;
use crate::application::ports::calendar_ports::CalendarUseCase;
use crate::common::di::AppState;

/// More people than this one change does not write to.
const MOST: usize = 250;

/// Two answers to one invitation must not undo each other: whatever reads
/// and then writes copies of an event holds the lock of its UID.
static BUSY: LazyLock<Vec<Mutex<()>>> =
    LazyLock::new(|| (0..256).map(|_| Mutex::new(())).collect());

async fn alone(uid: &str) -> MutexGuard<'static, ()> {
    let mut hasher = std::hash::DefaultHasher::new();
    uid.hash(&mut hasher);
    let n = BUSY.len() as u64;
    BUSY[(hasher.finish() % n) as usize].lock().await
}

/// An account events are sent to or come from.
#[derive(Clone, Debug, sqlx::FromRow)]
struct Account {
    id: Uuid,
    uid: String,
    name: String,
    email: String,
}

const ACCOUNT: &str = "SELECT u.id, coalesce(n.nc_uid, u.username) AS uid,
            coalesce(nullif(trim(p.display_name), ''), n.nc_uid, u.username) AS name,
            CASE WHEN u.email LIKE '%@no-email.invalid' THEN '' ELSE lower(u.email) END AS email
       FROM auth.users u
       LEFT JOIN inplace.nc_uids n ON n.user_id = u.id
       LEFT JOIN inplace.nc_profiles p ON p.user_id = u.id
      WHERE u.active AND NOT u.is_external AND u.username IS NOT NULL";

impl Account {
    async fn load(pool: &PgPool, id: Uuid) -> Result<Option<Self>, sqlx::Error> {
        sqlx::query_as(&format!("{ACCOUNT} AND u.id = $1"))
            .bind(id)
            .fetch_optional(pool)
            .await
    }

    /// The account behind the value of an `ATTENDEE` or `ORGANIZER`.
    async fn of(pool: &PgPool, who: &str) -> Result<Option<Self>, sqlx::Error> {
        let (by, value) = if let Some(email) = who.strip_prefix("mailto:") {
            ("lower(u.email)", email.to_owned())
        } else if let Some((_, uid)) = who.rsplit_once("principals/users/") {
            let uid = uid.trim_end_matches('/');
            let uid = urlencoding::decode(uid).map_or_else(|_| uid.into(), |u| u.into_owned());
            ("u.username", uid)
        } else {
            return Ok(None);
        };
        sqlx::query_as(&format!("{ACCOUNT} AND {by} = $1"))
            .bind(value)
            .fetch_optional(pool)
            .await
            .map(|found: Option<Self>| {
                found.filter(|a| !a.email.is_empty() || by != "lower(u.email)")
            })
    }

    /// Every way calendar programs write this account.
    fn addresses(&self) -> HashSet<String> {
        let mut out = HashSet::new();
        if !self.email.is_empty() {
            out.insert(format!("mailto:{}", self.email));
        }
        let uid = urlencoding::encode(&self.uid).to_lowercase();
        let base = super::dav::principal_href(&self.uid).to_lowercase();
        let at = [
            base.clone(),
            format!("principals/users/{uid}/"),
            format!("/principals/users/{uid}/"),
        ];
        for a in at {
            out.insert(a.trim_end_matches('/').to_owned());
            out.insert(a);
        }
        out
    }
}

/// An event in a calendar of `owner`: the calendar, and the whole object.
async fn copy_of(
    pool: &PgPool,
    owner: Uuid,
    uid: &str,
) -> Result<Option<(Uuid, Part)>, sqlx::Error> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT e.calendar_id, e.ical_data
           FROM caldav.calendar_events e JOIN caldav.calendars c ON c.id = e.calendar_id
          WHERE c.owner_id = $1 AND e.ical_uid = $2
            AND NOT EXISTS (SELECT 1 FROM inplace.nc_subscriptions s
                             WHERE s.calendar_id = c.id)
          ORDER BY e.calendar_id, e.recurrence_id NULLS FIRST",
    )
    .bind(owner)
    .bind(uid)
    .fetch_all(pool)
    .await?;
    let Some(calendar) = rows.first().map(|r| r.0) else {
        return Ok(None);
    };
    Ok(joined(rows, calendar).map(|object| (calendar, object)))
}

fn joined(rows: Vec<(Uuid, String)>, calendar: Uuid) -> Option<Part> {
    let rows: Vec<String> = rows
        .into_iter()
        .filter(|r| r.0 == calendar)
        .map(|r| r.1)
        .collect();
    Part::joined(&rows)
}

async fn object_in(pool: &PgPool, calendar: Uuid, uid: &str) -> Result<Option<Part>, sqlx::Error> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT calendar_id, ical_data FROM caldav.calendar_events
          WHERE calendar_id = $1 AND ical_uid = $2
          ORDER BY recurrence_id NULLS FIRST",
    )
    .bind(calendar)
    .bind(uid)
    .fetch_all(pool)
    .await?;
    Ok(joined(rows, calendar))
}

/// Where new invitations go: the calendar Nextcloud makes first, or else the
/// oldest one that takes events.
async fn first_calendar(pool: &PgPool, owner: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT c.id FROM caldav.calendars c
           LEFT JOIN inplace.nc_calendars n ON n.calendar_id = c.id
          WHERE c.owner_id = $1
            AND coalesce(n.components, 'VEVENT') LIKE '%VEVENT%'
            AND NOT EXISTS (SELECT 1 FROM inplace.nc_subscriptions s
                             WHERE s.calendar_id = c.id)
          ORDER BY n.uri IS NOT DISTINCT FROM 'personal' DESC, c.created_at, c.id
          LIMIT 1",
    )
    .bind(owner)
    .fetch_optional(pool)
    .await
}

fn failed(what: &'static str) -> impl Fn(sqlx::Error) {
    move |e| tracing::warn!(target: "oxicloud::inplace", error = %e, what, "invitations: a query failed")
}

/// Forward a request on the object `name` of `calendar`, and tell everybody
/// whom the change concerns. `owner` is whose calendar it is: whoever writes
/// in it for them invites and answers in their name, as on Nextcloud.
pub async fn forward(
    state: &Arc<AppState>,
    pool: &PgPool,
    req: Request,
    calendar: Uuid,
    owner: Uuid,
    name: String,
    href: &str,
) -> Response {
    let deletes = req.method().as_str() == "DELETE";
    let silent = req
        .headers()
        .get("schedule-reply")
        .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"F"));
    let (mut parts, body) = req.into_parts();
    let Ok(mut bytes) = axum::body::to_bytes(body, calendars::MAX_OBJECT).await else {
        return super::dav::status(axum::http::StatusCode::PAYLOAD_TOO_LARGE);
    };
    let mut new = None;
    let uid = if deletes {
        let upstream = names::upstream_for(pool, calendar, &name).await;
        let name = upstream.as_deref().unwrap_or(&name);
        Some(name.strip_suffix(".ics").unwrap_or(name).to_owned())
    } else {
        let text = String::from_utf8_lossy(&bytes);
        new = Part::read(&text);
        names::uid_in(&text)
    };
    let _alone = match &uid {
        Some(uid) => Some(alone(uid).await),
        None => None,
    };
    let old = match &uid {
        Some(uid) => object_in(pool, calendar, uid).await.unwrap_or_else(|e| {
            failed("the event before")(e);
            None
        }),
        None => None,
    };
    let told = match (
        &uid,
        [&old, &new].iter().any(|o| concerns_others(o.as_ref())),
    ) {
        (Some(uid), true) => plan(state, pool, owner, uid, old.as_ref(), new.as_ref()).await,
        _ => None,
    };
    let mut marked = false;
    let told = told
        .filter(|t| !(silent && deletes && t.out.iter().all(|(m, _)| m.method == Method::Reply)));
    if let (Some(told), Some(new)) = (&told, &mut new) {
        for (message, to) in &told.out {
            itip::note(new, message, to.status());
        }
        bytes = new.write().into();
        parts.headers.remove(header::CONTENT_LENGTH);
        marked = true;
    }
    let req = Request::from_parts(parts, axum::body::Body::from(bytes));
    let mut answer =
        calendars::forward_keeping_headers(state, pool, req, calendar, name, href).await;
    if !answer.status().is_success() {
        return answer;
    }
    if marked {
        // What is stored is not what was sent, so the client has to read it.
        answer.headers_mut().remove(header::ETAG);
    }
    if let Some(told) = told {
        told.deliver(state, pool).await;
    }
    answer
}

/// Seam, around the routes of Enoiko's own calendar page: an event changed or
/// deleted there tells the same people as over DAV.
pub async fn from_the_page(
    State(state): State<Arc<AppState>>,
    params: RawPathParams,
    req: Request,
    next: Next,
) -> Response {
    let id = |name| {
        let (_, value) = params.iter().find(|(key, _)| *key == name)?;
        Uuid::parse_str(value).ok()
    };
    let (Some(calendar), Some(event), Some(pool)) =
        (id("calendar_id"), id("event_id"), state.db_pool.clone())
    else {
        return next.run(req).await;
    };
    let pool = pool.as_ref();
    let known: Result<Option<(String, Uuid)>, _> = sqlx::query_as(
        "SELECT e.ical_uid, c.owner_id FROM caldav.calendar_events e
           JOIN caldav.calendars c ON c.id = e.calendar_id
          WHERE e.id = $1 AND c.id = $2",
    )
    .bind(event)
    .bind(calendar)
    .fetch_optional(pool)
    .await;
    let Ok(Some((uid, owner))) = known.map_err(failed("the event")) else {
        return next.run(req).await;
    };
    let _alone = alone(&uid).await;
    let old = object_in(pool, calendar, &uid).await;
    let answer = next.run(req).await;
    if !answer.status().is_success() {
        return answer;
    }
    if let Ok(old) = old.map_err(failed("the event before"))
        && concerns_others(old.as_ref())
        && let Ok(new) = object_in(pool, calendar, &uid)
            .await
            .map_err(failed("the event after"))
        && let Some(told) = plan(&state, pool, owner, &uid, old.as_ref(), new.as_ref()).await
    {
        told.deliver(&state, pool).await;
    }
    answer
}

fn concerns_others(object: Option<&Part>) -> bool {
    object.is_some_and(|o| itip::organizer(o).is_some())
}

/// How somebody is reached.
struct Reach {
    account: Option<Account>,
    /// Their address, when they get a mail.
    mail: Option<String>,
    /// It lies in the past.
    over: bool,
}

impl Reach {
    /// The `SCHEDULE-STATUS` of RFC 6638 §3.2.9.
    fn status(&self) -> &'static str {
        match (&self.account, &self.mail) {
            (_, Some(_)) => "1.1",
            (Some(_), None) => "1.2",
            (None, None) if self.over => "3.7",
            (None, None) => "5.0",
        }
    }
}

/// The messages of one change, and whom they go to.
struct Told {
    sender: Account,
    uid: String,
    out: Vec<(Message, Reach)>,
}

async fn plan(
    state: &AppState,
    pool: &PgPool,
    owner: Uuid,
    uid: &str,
    old: Option<&Part>,
    new: Option<&Part>,
) -> Option<Told> {
    let sender = Account::load(pool, owner)
        .await
        .map_err(failed("the sender"))
        .ok()??;
    let stamp = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let mut messages = itip::messages(old, new, &sender.addresses(), &stamp);
    if messages.len() > MOST {
        tracing::warn!(
            target: "oxicloud::inplace",
            sender = %owner,
            people = messages.len(),
            "invitations: only the first {MOST} people are told",
        );
        messages.truncate(MOST);
    }
    let mut known: HashMap<String, Option<Account>> = HashMap::new();
    let mut out = Vec::with_capacity(messages.len());
    for message in messages {
        let who = message.to.who();
        if !known.contains_key(&who) {
            let account = Account::of(pool, &who)
                .await
                .map_err(failed("the recipient"))
                .ok()?;
            known.insert(who.clone(), account);
        }
        let account = known.get(&who).cloned().flatten();
        let email = match &account {
            Some(a) => Some(a.email.clone()),
            None => who.strip_prefix("mailto:").map(str::to_owned),
        };
        let over = mail::is_over(&message.object, Utc::now());
        let mail = email.filter(|e| {
            state.email_sender.is_some()
                && message.important
                && !over
                && super::share_mail::valid(e)
        });
        let reach = Reach {
            account,
            mail,
            over,
        };
        out.push((message, reach));
    }
    (!out.is_empty()).then(|| Told {
        sender,
        uid: uid.to_owned(),
        out,
    })
}

impl Told {
    async fn deliver(self, state: &Arc<AppState>, pool: &PgPool) {
        let mut mails = Vec::new();
        for (message, reach) in self.out {
            if let Some(account) = &reach.account {
                let done = match message.method {
                    Method::Reply => {
                        let who = message.from.who();
                        enter(state, pool, account.id, &self.uid, &who, &message.answers)
                            .await
                            .map(|_| ())
                    }
                    _ => hand_over(state, pool, account.id, &self.uid, &message).await,
                };
                if let Err(e) = done {
                    tracing::warn!(target: "oxicloud::inplace", error = %e,
                        recipient = %account.id, "invitations: an event was not delivered");
                }
            }
            if let Some(to) = reach.mail {
                let answers_by_link = message.method == Method::Request;
                let link = if answers_by_link {
                    links::token(pool, self.sender.id, &self.uid, &message)
                        .await
                        .map_err(failed("a link"))
                        .ok()
                } else {
                    None
                };
                mails.push(mail::Mail {
                    message,
                    to,
                    recipient: reach.account.map(|a| a.id),
                    link,
                });
            }
        }
        if !mails.is_empty() {
            // A slow mail server does not hold up the calendar program.
            tokio::spawn(mail::send(Arc::clone(state), self.sender, mails));
        }
    }
}

type Failure = crate::common::errors::DomainError;

fn broken(e: sqlx::Error) -> Failure {
    Failure::internal_error("Invitations", e.to_string())
}

/// Put `object` into `calendar` as its owner. Upstream's service does it, so
/// that everybody else who sees the calendar learns of it.
async fn store(
    state: &AppState,
    owner: Uuid,
    calendar: Uuid,
    object: &Part,
) -> Result<(), Failure> {
    let service = state
        .calendar_use_case
        .as_ref()
        .ok_or_else(|| Failure::internal_error("Invitations", "There are no calendars"))?;
    let event = CreateEventICalDto {
        calendar_id: calendar.to_string(),
        ical_data: object.write(),
    };
    service.upsert_ical_objects(event, owner).await.map(|_| ())
}

async fn hand_over(
    state: &AppState,
    pool: &PgPool,
    recipient: Uuid,
    uid: &str,
    message: &Message,
) -> Result<(), Failure> {
    let copy = copy_of(pool, recipient, uid).await.map_err(broken)?;
    let Some(object) = itip::received(copy.as_ref().map(|c| &c.1), message) else {
        return Ok(());
    };
    let calendar = match copy {
        Some((calendar, _)) => Some(calendar),
        None => first_calendar(pool, recipient).await.map_err(broken)?,
    };
    match calendar {
        Some(calendar) => store(state, recipient, calendar, &object).await,
        None => Ok(()),
    }
}

/// Enter answers into the copy of the organizer `owner`; `false`: there is
/// nothing `who` was invited to.
async fn enter(
    state: &AppState,
    pool: &PgPool,
    owner: Uuid,
    uid: &str,
    who: &str,
    answers: &[itip::Answer],
) -> Result<bool, Failure> {
    let Some((calendar, mut object)) = copy_of(pool, owner, uid).await.map_err(broken)? else {
        return Ok(false);
    };
    let organizes = match Account::load(pool, owner).await.map_err(broken)? {
        Some(a) => itip::organizer(&object).is_some_and(|o| a.addresses().contains(&o.who())),
        None => false,
    };
    if !organizes || !itip::answered(&mut object, who, answers) {
        return Ok(false);
    }
    store(state, owner, calendar, &object).await?;
    Ok(true)
}
