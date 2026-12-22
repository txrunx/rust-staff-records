//! Working hours: people clock in and out, and editors correct mistakes.

use super::*;
use axum::extract::Query;
use redb::{ReadableTable, TableDefinition};

/// (person, start) -> JSON
const SHIFTS: TableDefinition<(u64, u64), &[u8]> = TableDefinition::new("staff_shifts");
const MINUTE: u64 = 60_000;
const DAY: u64 = 1440 * MINUTE;
/// Someone who is still clocked in after this long forgot to clock out.
const LONGEST_OPEN: u64 = 16 * 60 * MINUTE;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Shift {
    pub start: u64,
    pub end: Option<u64>,
    /// Minutes of break.
    pub pause: u32,
    pub note: String,
    /// Who added or changed it, if it wasn't the clock.
    pub changed_by: String,
}

impl Shift {
    /// Cut to full minutes, so it matches the times on the page.
    pub fn minutes(&self) -> u64 {
        self.end.map_or(0, |end| (end / MINUTE).saturating_sub(self.start / MINUTE + u64::from(self.pause)))
    }

    pub fn is_open(&self, now: u64) -> bool {
        self.end.is_none() && now < self.start + LONGEST_OPEN
    }

    pub fn is_forgotten(&self, now: u64) -> bool {
        self.end.is_none() && !self.is_open(now)
    }
}

/// "7 h 30 min"
pub fn hours_text(minutes: u64) -> String {
    format!("{} h {:02} min", minutes / 60, minutes % 60)
}

pub fn create_table(w: &Writer) -> Result<()> {
    w.0.open_table(SHIFTS)?;
    Ok(())
}

pub fn remove_all(w: &Writer, person: u64) -> Result<()> {
    Ok(w.0.open_table(SHIFTS)?.retain_in((person, 0)..=(person, u64::MAX), |_, _| false)?)
}

fn load(table: &impl ReadableTable<(u64, u64), &'static [u8]>, person: u64, from: u64, to: u64) -> Result<Vec<Shift>> {
    table.range((person, from)..(person, to))?.map(|row| Ok(serde_json::from_slice(row?.1.value())?)).collect()
}

/// The shifts that began in this time, oldest first.
pub fn shifts(r: &Reader, person: u64, from: u64, to: u64) -> Result<Vec<Shift>> {
    load(&r.0.open_table(SHIFTS)?, person, from, to)
}

/// Those that began in the month of `day`.
pub fn month(app: &App, r: &Reader, person: u64, day: Date) -> Result<Vec<Shift>> {
    let first = day.month_start();
    shifts(r, person, first.start_ms(&app.config), first.plus_days(31).month_start().start_ms(&app.config))
}

/// The shift that is going on right now.
pub fn current(r: &Reader, person: u64) -> Result<Option<Shift>> {
    let now = now_ms();
    Ok(shifts(r, person, now.saturating_sub(LONGEST_OPEN), u64::MAX)?.into_iter().rfind(|s| s.is_open(now)))
}

pub(super) fn store(w: &Writer, person: u64, shift: &Shift) -> Result<()> {
    w.0.open_table(SHIFTS)?.insert((person, shift.start), serde_json::to_vec(shift)?.as_slice())?;
    Ok(())
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Clock {
    pub pause: u32,
    pub note: String,
}

/// Clocks the signed-in user in, or out if they are in.
pub fn clock(app: &App, user: &User, is_in: bool, clock: &Clock) -> Result<Shift> {
    let note = text(&clock.note, "Note", 200)?;
    let (now, today) = (now_ms(), Date::today(&app.config));
    app.db.write(|w| {
        let book = Book::write(w)?;
        let person = book.of_user(user.id, today).filter(|p| p.is_here(today)).ok_or_else(no_record)?.id;
        let recent = load(&w.0.open_table(SHIFTS)?, person, now.saturating_sub(DAY), u64::MAX)?;
        let open = recent.iter().rfind(|s| s.is_open(now));
        let shift = match (is_in, open) {
            (true, None) => Shift { start: now, end: None, pause: 0, note, changed_by: String::new() },
            (true, Some(_)) => return Err(AppError::conflict("You are already clocked in")),
            (false, None) => return Err(AppError::conflict("You aren't clocked in")),
            (false, Some(open)) => {
                let shift = Shift { end: Some(now), pause: clock.pause, note, ..open.clone() };
                check_pause(&shift)?;
                shift
            }
        };
        store(w, person, &shift)?;
        Ok(shift)
    })
}

fn check_pause(shift: &Shift) -> Result<()> {
    let length = shift.end.map_or(0, |end| end / MINUTE - shift.start / MINUTE);
    if shift.pause > 0 && u64::from(shift.pause) >= length {
        return Err(AppError::invalid("The break is longer than the time at work"));
    }
    Ok(())
}

/// "08:30" in minutes.
fn time_of_day(text: &str) -> Result<u64> {
    let bad = || AppError::invalid("Times must look like 08:30");
    let (hours, minutes) = text.trim().split_once(':').ok_or_else(bad)?;
    let part = |t: &str, below: u64| if t.len() == 2 { t.parse::<u64>().ok().filter(|n| *n < below) } else { None };
    Ok(part(hours, 24).ok_or_else(bad)? * 60 + part(minutes, 60).ok_or_else(bad)?)
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct NewShift {
    pub date: String,
    pub start: String,
    /// Earlier than the start means the next day.
    pub end: String,
    #[serde(default)]
    pub pause: u32,
    #[serde(default)]
    pub note: String,
}

/// Adds a shift, or replaces the one that began at `old`.
pub fn save(app: &App, user: &User, person: u64, old: Option<u64>, new: &NewShift) -> Result<Shift> {
    user.need(Role::Editor)?;
    let day = Date::parse(&new.date).ok_or_else(|| AppError::invalid("Enter a valid date"))?;
    let (from, mut to) = (time_of_day(&new.start)?, time_of_day(&new.end)?);
    if to == from {
        return Err(AppError::invalid("The end can't be the same as the start"));
    }
    if to < from {
        to += 1440;
    }
    let midnight = day.start_ms(&app.config);
    let shift = Shift {
        start: midnight + from * MINUTE, end: Some(midnight + to * MINUTE), pause: new.pause,
        note: text(&new.note, "Note", 200)?, changed_by: user.name.clone(),
    };
    check_pause(&shift)?;
    if shift.end > Some(now_ms()) {
        return Err(AppError::invalid("Hours can be added once they are over"));
    }
    app.db.write(|w| {
        require(w.get::<Person>(PEOPLE, person)?, "Person")?;
        if let Some(old) = old {
            require(w.0.open_table(SHIFTS)?.remove((person, old))?.map(|_| ()), "Shift")?;
        }
        let end = shift.end.unwrap_or(shift.start);
        let near = load(&w.0.open_table(SHIFTS)?, person, shift.start.saturating_sub(DAY), end)?;
        // One without an end only blocks the minute it began, or while it's going on.
        let now = now_ms();
        if near.iter().any(|s| s.end.unwrap_or(if s.is_open(now) { now } else { s.start + MINUTE }) > shift.start) {
            return Err(AppError::invalid("This overlaps with other hours of that day"));
        }
        store(w, person, &shift)?;
        Ok(shift)
    })
}

pub fn remove(app: &App, user: &User, person: u64, start: u64) -> Result<()> {
    user.need(Role::Editor)?;
    app.db.write(|w| require(w.0.open_table(SHIFTS)?.remove((person, start))?.map(|_| ()), "Shift"))
}

#[derive(Deserialize, Default)]
pub struct ChosenMonth {
    /// Like "2026-12".
    #[serde(default)]
    month: String,
}

impl ChosenMonth {
    /// Its first day. Anything unreadable is the current month.
    pub fn first(&self, app: &App) -> Date {
        Date::parse(&format!("{}-01", self.month)).unwrap_or_else(|| Date::today(&app.config).month_start())
    }
}

async fn api_month(State(app): State<App>, user: User, Path(id): Path<u64>, Query(chosen): Query<ChosenMonth>) -> Result<Json<Vec<Shift>>> {
    user.need(Role::Editor)?;
    app.db.read(|r| month(&app, r, id, chosen.first(&app))).map(Json)
}

async fn api_add(State(app): State<App>, user: User, Path(id): Path<u64>, Json(new): Json<NewShift>) -> Result<Json<Shift>> {
    save(&app, &user, id, None, &new).map(Json)
}

async fn api_set(State(app): State<App>, user: User, Path((id, start)): Path<(u64, u64)>, Json(new): Json<NewShift>) -> Result<Json<Shift>> {
    save(&app, &user, id, Some(start), &new).map(Json)
}

async fn api_remove(State(app): State<App>, user: User, Path((id, start)): Path<(u64, u64)>) -> Result<Json<Value>> {
    remove(&app, &user, id, start)?;
    Ok(Json(json!({ "deleted": start })))
}

async fn api_clock_in(State(app): State<App>, user: User, Json(new): Json<Clock>) -> Result<Json<Shift>> {
    clock(&app, &user, true, &new).map(Json)
}

async fn api_clock_out(State(app): State<App>, user: User, Json(new): Json<Clock>) -> Result<Json<Shift>> {
    clock(&app, &user, false, &new).map(Json)
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/staff/{id}/shifts", get(api_month).post(api_add))
        .route("/api/staff/{id}/shifts/{start}", put(api_set).delete(api_remove))
        .route("/api/my-time/clock-in", post(api_clock_in))
        .route("/api/my-time/clock-out", post(api_clock_out))
}
