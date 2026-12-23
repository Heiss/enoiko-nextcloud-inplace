//! The logo the apps show (decision `nc-theming-logo.md`).
//!
//! Upstream's capabilities name `<base>/logo.png` as `theming.logo` and
//! `logoheader`, a file Enoiko does not ship, so the Android and iOS apps
//! showed no logo in the account header. The reference names
//! `/core/img/logo/logo.svg?v=0`, the address this layer answers with
//! Enoiko's own logo (not Nextcloud's artwork).
//!
//! An administrator can give the instance its own name, slogan, addresses,
//! colours, logo and background, as in Nextcloud's theming app (decision
//! `nc-theming.md`). The apps read them from the capabilities; Enoiko's web
//! interface has themes of its own (upstream's "Appearance").

use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::body::{Body, Bytes, to_bytes};
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get as serve;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sqlx::PgPool;
use utoipa::ToSchema;

use crate::common::di::AppState;
use crate::interfaces::api::policy_router::{GatedRouter, delete, get, put};
use crate::interfaces::errors::{ApiErrorBody, AppError};
use crate::interfaces::middleware::auth::AuthUser;

/// Where the reference serves its logo, the query included.
const LOGO: &str = "/core/img/logo/logo.svg";
const LOGO_QUERY: &str = "?v=0";
/// What upstream's capabilities name.
const UPSTREAM_LOGO: &str = "/logo.png";

/// A copy of `frontend/static/logo/logo-plain.svg`: the image's Rust build
/// stages copy `src/` only, so the file the web build serves is out of reach.
static SVG: &str = include_str!("logo.svg");

/// The picture behind `/core/img/{group}/{name}`, when it is the logo.
pub fn picture(group: &str, name: &str) -> Option<&'static str> {
    (group == "logo" && name == "logo.svg").then_some(SVG)
}

/// Point upstream's logo URL at the one this layer serves.
pub fn logo_url(upstream: &str) -> Option<String> {
    let base = upstream.strip_suffix(UPSTREAM_LOGO)?;
    Some(format!("{base}{LOGO}{LOGO_QUERY}"))
}

// ───────────────────────────── settings ────────────────────────────

/// What an administrator can set. Empty: the default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct ThemingDto {
    /// What the apps call this server.
    pub name: String,
    pub slogan: String,
    /// Where the name leads.
    pub url: String,
    pub imprint_url: String,
    pub privacy_url: String,
    /// `#rrggbb`
    pub primary_color: String,
    /// `#rrggbb`; without one the background has the primary colour.
    pub background_color: String,
}

/// The settings and what is uploaded beside them.
#[derive(Debug, Serialize, ToSchema)]
pub struct ThemingStateDto {
    pub settings: ThemingDto,
    pub has_logo: bool,
    pub has_background: bool,
    /// Rises with every change; part of the pictures' addresses.
    pub revision: i64,
}

const MAX_TEXT: usize = 250;
const MAX_URL: usize = 500;
pub const MAX_IMAGE: usize = 5 * 1024 * 1024;

impl ThemingDto {
    fn fields(&self) -> [(&'static str, &String); 7] {
        [
            ("name", &self.name),
            ("slogan", &self.slogan),
            ("url", &self.url),
            ("imprintUrl", &self.imprint_url),
            ("privacyUrl", &self.privacy_url),
            ("primary_color", &self.primary_color),
            ("background_color", &self.background_color),
        ]
    }

    /// Set one value by Nextcloud's name for it; other names are ignored.
    pub fn set(&mut self, key: &str, value: String) {
        match key {
            "name" => self.name = value,
            "slogan" => self.slogan = value,
            "url" => self.url = value,
            "imprintUrl" => self.imprint_url = value,
            "privacyUrl" => self.privacy_url = value,
            "primary_color" => self.primary_color = value,
            "background_color" => self.background_color = value,
            _ => {}
        }
    }

    /// Tidied up, or what is wrong with it.
    pub fn checked(self) -> Result<Self, &'static str> {
        let out = Self {
            name: plain(&self.name),
            slogan: plain(&self.slogan),
            url: self.url.trim().to_owned(),
            imprint_url: self.imprint_url.trim().to_owned(),
            privacy_url: self.privacy_url.trim().to_owned(),
            primary_color: self.primary_color.trim().to_lowercase(),
            background_color: self.background_color.trim().to_lowercase(),
        };
        if [&out.name, &out.slogan]
            .iter()
            .any(|t| t.chars().count() > MAX_TEXT)
        {
            return Err("The given text is too long");
        }
        for u in [&out.url, &out.imprint_url, &out.privacy_url] {
            let web = url::Url::parse(u).is_ok_and(|u| matches!(u.scheme(), "http" | "https"));
            if !u.is_empty() && (!web || u.len() > MAX_URL) {
                return Err("The given address is not a web address");
            }
        }
        for c in [&out.primary_color, &out.background_color] {
            if !c.is_empty() && rgb(c).is_none() {
                return Err("The given color is invalid");
            }
        }
        Ok(out)
    }
}

/// Without markup and control characters: Nextcloud takes tags out of the
/// name too, and the apps show these texts as they come.
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, tag)) = rest.split_once('<') {
        out.push_str(before);
        rest = tag.split_once('>').map_or("", |(_, after)| after);
    }
    out.push_str(rest);
    out.retain(|c| !c.is_control());
    out.trim().to_owned()
}

/// The pictures that can be set, by Nextcloud's names.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Logo,
    Background,
}

impl Kind {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "logo" => Some(Kind::Logo),
            "background" => Some(Kind::Background),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Kind::Logo => "logo",
            Kind::Background => "background",
        }
    }
}

/// The type of a picture, from its bytes; `None` for anything else.
pub fn image_type(data: &[u8]) -> Option<&'static str> {
    match data {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xff, 0xd8, 0xff, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("image/webp"),
        _ => {
            let text = std::str::from_utf8(data)
                .ok()?
                .trim_start_matches('\u{feff}');
            let text = text.trim_start();
            let svg = text.starts_with("<svg")
                || (text.starts_with("<?xml") || text.starts_with("<!--")) && text.contains("<svg");
            svg.then_some("image/svg+xml")
        }
    }
}

// ────────────────────────────── store ──────────────────────────────

/// How long another process's change may go unnoticed.
const FRESH: Duration = Duration::from_secs(5);

/// The settings in force, with the capability answers made from them.
#[derive(Default)]
struct Current {
    settings: ThemingDto,
    logo: bool,
    background: bool,
    revision: i64,
    /// OCS v1 and v2.
    bodies: [OnceLock<Bytes>; 2],
}

static CURRENT: RwLock<Option<(Instant, Arc<Current>)>> = RwLock::new(None);

fn remembered() -> Option<(Instant, Arc<Current>)> {
    CURRENT.read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn remember(current: Option<Arc<Current>>) {
    *CURRENT.write().unwrap_or_else(|e| e.into_inner()) = current.map(|c| (Instant::now(), c));
}

async fn revision(pool: &PgPool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT coalesce(max(revision), 0) FROM inplace.nc_theming_revision")
        .fetch_one(pool)
        .await
}

async fn load(pool: &PgPool) -> Result<Current, sqlx::Error> {
    // Read first: a change in between is then seen as one next time.
    let revision = revision(pool).await?;
    let values: Vec<(String, String)> = sqlx::query_as("SELECT key, value FROM inplace.nc_theming")
        .fetch_all(pool)
        .await?;
    let images: Vec<String> = sqlx::query_scalar("SELECT kind FROM inplace.nc_theming_images")
        .fetch_all(pool)
        .await?;
    let mut settings = ThemingDto::default();
    for (key, value) in values {
        settings.set(&key, value);
    }
    let has = |kind: Kind| images.iter().any(|i| i == kind.name());
    Ok(Current {
        settings,
        logo: has(Kind::Logo),
        background: has(Kind::Background),
        revision,
        bodies: Default::default(),
    })
}

/// What is in force. A database that does not answer leaves the last known.
async fn current(pool: &PgPool) -> Arc<Current> {
    let known = remembered();
    if let Some((at, c)) = &known
        && at.elapsed() < FRESH
    {
        return c.clone();
    }
    let known = known.map(|(_, c)| c);
    let now = match revision(pool).await {
        Ok(r) if known.as_ref().is_some_and(|c| c.revision == r) => Ok(None),
        Ok(_) => load(pool).await.map(Some),
        Err(e) => Err(e),
    };
    let now = match (now, known) {
        (Ok(Some(c)), _) => Arc::new(c),
        (Ok(None), Some(c)) => c,
        (Ok(None), None) => Arc::default(),
        (Err(e), known) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "theming not read");
            return known.unwrap_or_default();
        }
    };
    remember(Some(now.clone()));
    now
}

async fn touch(tx: &mut sqlx::PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO inplace.nc_theming_revision (one, revision) VALUES (TRUE, 1)
         ON CONFLICT (one) DO UPDATE SET revision = inplace.nc_theming_revision.revision + 1",
    )
    .execute(tx)
    .await?;
    Ok(())
}

/// Was anything ever set here, be it back to the default?
pub async fn ever_set(pool: &PgPool) -> Result<bool, sqlx::Error> {
    Ok(revision(pool).await? > 0)
}

/// Store the settings, all of them.
pub async fn store(pool: &PgPool, settings: &ThemingDto) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    put_settings(&mut tx, settings).await?;
    tx.commit().await?;
    remember(None);
    Ok(())
}

/// `store` within a transaction; other processes see it as any change.
pub async fn put_settings(
    tx: &mut sqlx::PgConnection,
    settings: &ThemingDto,
) -> Result<(), sqlx::Error> {
    touch(&mut *tx).await?;
    sqlx::query("DELETE FROM inplace.nc_theming")
        .execute(&mut *tx)
        .await?;
    for (key, value) in settings.fields() {
        if !value.is_empty() {
            sqlx::query("INSERT INTO inplace.nc_theming (key, value) VALUES ($1, $2)")
                .bind(key)
                .bind(value)
                .execute(&mut *tx)
                .await?;
        }
    }
    Ok(())
}

/// Store a picture with its type (`image_type`), or take it away.
pub async fn store_image(
    pool: &PgPool,
    kind: Kind,
    image: Option<(&str, &[u8])>,
) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    put_image(&mut tx, kind, image).await?;
    tx.commit().await?;
    remember(None);
    Ok(())
}

/// `store_image` within a transaction.
pub async fn put_image(
    tx: &mut sqlx::PgConnection,
    kind: Kind,
    image: Option<(&str, &[u8])>,
) -> Result<(), sqlx::Error> {
    touch(&mut *tx).await?;
    match image {
        Some((mime, data)) => {
            sqlx::query(
                "INSERT INTO inplace.nc_theming_images (kind, mime, data) VALUES ($1, $2, $3)
                 ON CONFLICT (kind) DO UPDATE SET mime = EXCLUDED.mime, data = EXCLUDED.data",
            )
            .bind(kind.name())
            .bind(mime)
            .bind(data)
            .execute(&mut *tx)
            .await?
        }
        None => {
            sqlx::query("DELETE FROM inplace.nc_theming_images WHERE kind = $1")
                .bind(kind.name())
                .execute(&mut *tx)
                .await?
        }
    };
    Ok(())
}

// ─────────────────────────── capabilities ──────────────────────────

/// Seam (ocs_handler.rs): the capabilities answer `body` (OCS `version`),
/// with the instance's own theming when it has one.
pub async fn themed(state: &AppState, body: Bytes, version: u8) -> Bytes {
    let Some(pool) = state.db_pool.as_deref() else {
        return body;
    };
    let current = current(pool).await;
    if !current.logo && !current.background && current.settings == ThemingDto::default() {
        return body;
    }
    current.bodies[usize::from(version != 1)]
        .get_or_init(|| {
            let mut payload: Value = match serde_json::from_slice(&body) {
                Ok(p) => p,
                Err(_) => return body.clone(),
            };
            if let Some(theming) = payload
                .pointer_mut("/ocs/data/capabilities/theming")
                .and_then(Value::as_object_mut)
            {
                apply(theming, &current, &state.core.config.base_url());
            }
            serde_json::to_vec(&payload).map_or_else(|_| body.clone(), Bytes::from)
        })
        .clone()
}

fn apply(theming: &mut Map<String, Value>, current: &Current, base: &str) {
    let base = base.trim_end_matches('/');
    let s = &current.settings;
    for (key, value) in [
        ("name", &s.name),
        ("slogan", &s.slogan),
        ("url", &s.url),
        ("imprintUrl", &s.imprint_url),
        ("privacyUrl", &s.privacy_url),
    ] {
        if !value.is_empty() {
            theming.insert(key.into(), value.as_str().into());
        }
    }
    let mut put = |key: &str, value: Value| theming.insert(key.into(), value);
    if let Some(c) = rgb(&s.primary_color) {
        let color = s.primary_color.as_str();
        for key in ["color", "primaryColor", "defaultPrimaryColor"] {
            put(key, color.into());
        }
        put("color-text", text_on(c).into());
        put("inverted", (text_on(c) == BLACK).into());
        let bright = on_bright(c).unwrap_or_else(|| color.to_owned());
        put("color-element", bright.as_str().into());
        put("color-element-bright", bright.into());
        put(
            "color-element-dark",
            on_dark(c).unwrap_or_else(|| color.to_owned()).into(),
        );
    }
    let plain = [&s.background_color, &s.primary_color]
        .into_iter()
        .find(|c| !c.is_empty());
    if let Some((c, color)) = plain.and_then(|c| Some((rgb(c)?, c.as_str()))) {
        for key in ["background", "backgroundColor", "defaultBackgroundColor"] {
            put(key, color.into());
        }
        put("background-text", text_on(c).into());
        put("background-plain", true.into());
    }
    let image = |kind: Kind, query: &str| {
        format!(
            "{base}/apps/theming/image/{}?{query}v={}",
            kind.name(),
            current.revision
        )
    };
    if current.background {
        put("background", image(Kind::Background, "").into());
        put("background-plain", false.into());
        put("background-default", false.into());
    }
    if current.logo {
        for key in ["logo", "logoheader", "favicon"] {
            put(key, image(Kind::Logo, "useSvg=1&").into());
        }
    }
    put(
        "cacheBuster",
        format!("{:08x}", current.revision as u32).into(),
    );
}

const BLACK: &str = "#000000";
const WHITE: &str = "#ffffff";

/// `#rgb` or `#rrggbb`.
fn rgb(color: &str) -> Option<[u8; 3]> {
    let hex = color.strip_prefix('#')?;
    if !hex.is_ascii() {
        return None;
    }
    let part = |i: usize| match hex.len() {
        3 => u8::from_str_radix(&hex[i..=i], 16).ok().map(|v| v * 17),
        6 => u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok(),
        _ => None,
    };
    Some([part(0)?, part(1)?, part(2)?])
}

/// The colour of text on `c`: white while that is readable (WCAG's 4.5).
fn text_on(c: [u8; 3]) -> &'static str {
    let [r, g, b] = c.map(|v| {
        let v = f64::from(v) / 255.0;
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if 1.05 / (luminance + 0.05) < 4.5 {
        BLACK
    } else {
        WHITE
    }
}

/// The colour for elements on a bright background, where `c` itself is too
/// dark or too bright to tell apart (measured on the reference).
fn on_bright(c: [u8; 3]) -> Option<String> {
    on_dark(c).or_else(|| (lightness(c) > 0.8).then(|| relit(c, -0.3)))
}

/// The same on a dark background, where only dark colours change.
fn on_dark(c: [u8; 3]) -> Option<String> {
    (lightness(c) < 0.2).then(|| relit(c, 0.3))
}

fn lightness(c: [u8; 3]) -> f64 {
    let (max, min) = (c.iter().max(), c.iter().min());
    f64::from(max.copied().unwrap_or(0) as u16 + min.copied().unwrap_or(0) as u16) / 510.0
}

/// `c` with its HSL lightness moved by `by`, hue and saturation kept.
fn relit(c: [u8; 3], by: f64) -> String {
    let l = lightness(c);
    // Half the distance between the strongest and the weakest channel that
    // full saturation would have at a lightness.
    let span = |l: f64| l.min(1.0 - l);
    let scale = if span(l) == 0.0 {
        0.0
    } else {
        span(l + by) / span(l)
    };
    let [r, g, b] = c.map(|v| {
        let v = (l + by) + (f64::from(v) / 255.0 - l) * scale;
        (v * 255.0).round().clamp(0.0, 255.0) as u8
    });
    format!("#{r:02x}{g:02x}{b:02x}")
}

// ───────────────────────────── addresses ───────────────────────────

/// The pictures, for everyone: the apps load them before the sign-in.
pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/apps/theming/image/{kind}", serve(image))
        .route("/index.php/apps/theming/image/{kind}", serve(image))
}

async fn image(State(state): State<Arc<AppState>>, Path(kind): Path<String>) -> Response {
    let (Some(kind), Some(pool)) = (Kind::parse(&kind), state.db_pool.as_deref()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let row: Result<Option<(String, Vec<u8>)>, sqlx::Error> =
        sqlx::query_as("SELECT mime, data FROM inplace.nc_theming_images WHERE kind = $1")
            .bind(kind.name())
            .fetch_optional(pool)
            .await;
    match row {
        // The disposition makes `security_headers` treat it as an uploaded
        // file: an SVG opened on its own runs nothing.
        Ok(Some((mime, data))) => (
            [
                (header::CONTENT_TYPE, mime.as_str()),
                (header::CACHE_CONTROL, "public, max-age=3600"),
                (header::CONTENT_DISPOSITION, "attachment"),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            data,
        )
            .into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::warn!(target: "oxicloud::inplace", error = %e, "theming picture not read");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

// ──────────────────────── administration ───────────────────────────

/// Seam (routes.rs): merged into the admin router, which carries the admin
/// role and scope for everything under it.
pub fn admin_routes() -> GatedRouter<Arc<AppState>> {
    GatedRouter::new()
        .route("/nextcloud/theming", get(get_theming))
        .route("/nextcloud/theming", put(put_theming))
        .route("/nextcloud/theming/{kind}", put(put_theming_image))
        .route("/nextcloud/theming/{kind}", delete(delete_theming_image))
}

fn pool(state: &AppState) -> Result<Arc<PgPool>, AppError> {
    state
        .db_pool
        .clone()
        .ok_or_else(|| AppError::internal_error("no database"))
}

fn db_error(e: sqlx::Error) -> AppError {
    AppError::internal_error(format!("theming: {e}"))
}

async fn answer(pool: &PgPool) -> Result<Json<ThemingStateDto>, AppError> {
    let c = load(pool).await.map_err(db_error)?;
    Ok(Json(ThemingStateDto {
        has_logo: c.logo,
        has_background: c.background,
        revision: c.revision,
        settings: c.settings,
    }))
}

fn changed(user: &AuthUser, what: &str) {
    tracing::info!(
        target: "audit",
        event = "theming.changed",
        caller_id = %user.id,
        what,
        "instance name, colours or pictures changed",
    );
}

/// GET /api/admin/nextcloud/theming — what the apps show of this instance.
#[utoipa::path(
    get,
    path = "/api/admin/nextcloud/theming",
    responses((status = 200, description = "The settings", body = ThemingStateDto)),
    tag = "admin"
)]
pub async fn get_theming(
    State(state): State<Arc<AppState>>,
) -> Result<Json<ThemingStateDto>, AppError> {
    answer(&*pool(&state)?).await
}

/// PUT /api/admin/nextcloud/theming — set all of them; empty is the default.
#[utoipa::path(
    put,
    path = "/api/admin/nextcloud/theming",
    request_body = ThemingDto,
    responses(
        (status = 200, description = "The settings as stored", body = ThemingStateDto),
        (status = 400, description = "Not a colour, a web address or a short text", body = ApiErrorBody),
    ),
    tag = "admin"
)]
pub async fn put_theming(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Json(settings): Json<ThemingDto>,
) -> Result<Json<ThemingStateDto>, AppError> {
    let settings = settings.checked().map_err(AppError::bad_request)?;
    let pool = pool(&state)?;
    store(&pool, &settings).await.map_err(db_error)?;
    changed(&user, "settings");
    answer(&pool).await
}

fn kind_of(name: &str) -> Result<Kind, AppError> {
    Kind::parse(name).ok_or_else(|| AppError::not_found("Only a logo and a background"))
}

/// PUT /api/admin/nextcloud/theming/{kind} — a picture, as the body.
#[utoipa::path(
    put,
    path = "/api/admin/nextcloud/theming/{kind}",
    params(("kind" = String, Path, description = "`logo` or `background`")),
    request_body(content_type = "application/octet-stream", description = "The file, up to 5 MB"),
    responses(
        (status = 200, description = "The settings", body = ThemingStateDto),
        (status = 400, description = "Not a picture, or too large", body = ApiErrorBody),
        (status = 404, description = "No such picture", body = ApiErrorBody),
    ),
    tag = "admin"
)]
pub async fn put_theming_image(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(kind): Path<String>,
    body: Body,
) -> Result<Json<ThemingStateDto>, AppError> {
    let kind = kind_of(&kind)?;
    let data = to_bytes(body, MAX_IMAGE)
        .await
        .map_err(|_| AppError::bad_request("The picture is larger than 5 MB"))?;
    let mime = image_type(&data).ok_or_else(|| {
        AppError::bad_request("Unsupported image type: use SVG, PNG, JPEG, GIF or WebP")
    })?;
    let pool = pool(&state)?;
    store_image(&pool, kind, Some((mime, &data)))
        .await
        .map_err(db_error)?;
    changed(&user, kind.name());
    answer(&pool).await
}

/// DELETE /api/admin/nextcloud/theming/{kind} — back to the default picture.
#[utoipa::path(
    delete,
    path = "/api/admin/nextcloud/theming/{kind}",
    params(("kind" = String, Path, description = "`logo` or `background`")),
    responses(
        (status = 200, description = "The settings", body = ThemingStateDto),
        (status = 404, description = "No such picture", body = ApiErrorBody),
    ),
    tag = "admin"
)]
pub async fn delete_theming_image(
    State(state): State<Arc<AppState>>,
    user: AuthUser,
    Path(kind): Path<String>,
) -> Result<Json<ThemingStateDto>, AppError> {
    let kind = kind_of(&kind)?;
    let pool = pool(&state)?;
    store_image(&pool, kind, None).await.map_err(db_error)?;
    changed(&user, kind.name());
    answer(&pool).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn upstream_logo_points_at_the_served_one() {
        assert_eq!(
            logo_url("https://cloud.example/logo.png").as_deref(),
            Some("https://cloud.example/core/img/logo/logo.svg?v=0")
        );
        assert_eq!(logo_url("https://cloud.example/custom.svg"), None);
    }

    #[test]
    fn only_the_logo_is_served() {
        assert!(picture("logo", "logo.svg").is_some_and(|s| s.starts_with("<svg")));
        assert!(picture("filetypes", "logo.svg").is_none());
    }

    fn near(a: &str, b: &str) -> bool {
        let (a, b) = (rgb(a).unwrap(), rgb(b).unwrap());
        a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 1)
    }

    /// Colour, text on it, element on a bright and on a dark background, as
    /// the reference answered them.
    #[test]
    fn colours_are_derived_as_on_the_reference() {
        for (color, text, bright, dark) in [
            ("#00679e", WHITE, "#00679e", "#00679e"),
            ("#ff8800", BLACK, "#ff8800", "#ff8800"),
            ("#7f7f7f", BLACK, "#7f7f7f", "#7f7f7f"),
            ("#1155ff", WHITE, "#1155ff", "#1155ff"),
            ("#111111", WHITE, "#5e5e5e", "#5e5e5e"),
            ("#000000", WHITE, "#4d4d4d", "#4d4d4d"),
            ("#ffffff", BLACK, "#b3b3b3", "#ffffff"),
            ("#cccccc", BLACK, "#cccccc", "#cccccc"),
            ("#d9d9d9", BLACK, "#8c8c8c", "#d9d9d9"),
            ("#f0f0ff", BLACK, "#5757ff", "#f0f0ff"),
            ("#ccffcc", BLACK, "#33ff33", "#ccffcc"),
            ("#ffffcc", BLACK, "#ffff33", "#ffffcc"),
            ("#ffff99", BLACK, "#ffff99", "#ffff99"),
            ("#002200", WHITE, "#00bb00", "#00bb00"),
            ("#001133", WHITE, "#0044cc", "#0044cc"),
            ("#333333", WHITE, "#333333", "#333333"),
            ("#000099", WHITE, "#000099", "#000099"),
            ("#abc", BLACK, "#abc", "#abc"),
        ] {
            let c = rgb(color).unwrap();
            assert_eq!(text_on(c), text, "{color}");
            let b = on_bright(c).unwrap_or_else(|| color.into());
            let d = on_dark(c).unwrap_or_else(|| color.into());
            assert!(near(&b, bright), "{color} bright {b}");
            assert!(near(&d, dark), "{color} dark {d}");
        }
    }

    #[test]
    fn settings_are_tidied_or_refused() {
        let ok = ThemingDto {
            name: " My <b>Cloud</b> ".into(),
            slogan: "A & b".into(),
            url: "https://example.org/x".into(),
            primary_color: "#FF8800".into(),
            ..Default::default()
        }
        .checked()
        .unwrap();
        assert_eq!((&*ok.name, &*ok.slogan), ("My Cloud", "A & b"));
        assert_eq!(ok.primary_color, "#ff8800");
        let bad = |key: &str, value: &str| {
            let mut s = ThemingDto::default();
            s.set(key, value.into());
            s.checked().is_err()
        };
        assert!(bad("url", "javascript:x"));
        assert!(bad("primary_color", "red"));
        assert!(bad("background_color", "#ff88"));
        assert!(bad("primary_color", "#ü1"));
        assert!(bad("name", &"x".repeat(MAX_TEXT + 1)));
    }

    #[test]
    fn pictures_are_known_by_their_bytes() {
        assert_eq!(image_type(b"\x89PNG\r\n"), Some("image/png"));
        assert_eq!(
            image_type(b"<?xml version='1.0'?>\n<svg/>"),
            Some("image/svg+xml")
        );
        assert_eq!(image_type(b"<html><svg/></html>"), None);
        assert_eq!(image_type(b""), None);
    }

    #[test]
    fn only_what_is_set_changes() {
        let mut theming = json!({ "name": "Nextcloud", "color": "#00679e",
            "background": "#00679e", "background-plain": true, "slogan": "s" });
        let current = Current {
            settings: ThemingDto {
                name: "Cloud".into(),
                primary_color: "#ff8800".into(),
                ..Default::default()
            },
            logo: true,
            revision: 3,
            ..Default::default()
        };
        apply(
            theming.as_object_mut().unwrap(),
            &current,
            "https://c.example/",
        );
        assert_eq!(theming["name"], "Cloud");
        assert_eq!(theming["slogan"], "s");
        assert_eq!(theming["background"], "#ff8800");
        assert_eq!(theming["inverted"], true);
        assert_eq!(
            theming["logo"],
            "https://c.example/apps/theming/image/logo?useSvg=1&v=3"
        );
    }
}
