//! Staff records, leave and working hours. People ask for leave and clock in
//! themselves; their leader or an editor decides.

mod hours;
mod mine;
mod pages;
#[cfg(test)]
mod tests;

pub use pages::MENU;

use crate::auth::{is_account, Role, User};
use crate::date::Date;
use crate::db::{require, Reader, Writer};
use crate::error::{AppError, Result};
use crate::input::{email, required, text};
use crate::{alerts, now_ms, App};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const PEOPLE: &str = "staff_people";
const LEAVES: &str = "staff_leaves";
const CORRECTIONS: &str = "staff_corrections";
const DAYS_OFF: &str = "staff_days_off";

/// Longer than this is most likely a wrong year.
const LONGEST_LEAVE: usize = 731;
/// How far back people can report their own leave, like a sick day.
const DAYS_BACK: u32 = 31;

/// Days are counted in halves, so half days stay exact.
type Halves = i32;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Person {
    #[serde(default)]
    id: u64,
    name: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    phone: String,
    #[serde(default)]
    job: String,
    #[serde(default)]
    team: String,
    started: Date,
    #[serde(default)]
    ended: Option<Date>,
    /// The account this person signs in with.
    #[serde(default)]
    user: Option<u64>,
    /// The person who decides about their leave.
    #[serde(default)]
    leader: Option<u64>,
    /// Paid holiday for a full year, in half days.
    holiday_halves: Halves,
    /// Monday to Sunday.
    works: [bool; 7],
    #[serde(default)]
    notes: String,
}

impl Person {
    fn is_here(&self, day: Date) -> bool {
        self.started <= day && !self.has_left(day)
    }

    fn has_left(&self, day: Date) -> bool {
        self.ended.is_some_and(|end| end < day)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// The only one that uses up the yearly days.
    Holiday,
    Sick,
    Unpaid,
    Family,
    Other,
}

impl Kind {
    const ALL: [Kind; 5] = [Kind::Holiday, Kind::Sick, Kind::Unpaid, Kind::Family, Kind::Other];

    fn key(self) -> &'static str {
        match self {
            Kind::Holiday => "holiday",
            Kind::Sick => "sick",
            Kind::Unpaid => "unpaid",
            Kind::Family => "family",
            Kind::Other => "other",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Holiday => "Holiday",
            Kind::Sick => "Sick",
            Kind::Unpaid => "Unpaid leave",
            Kind::Family => "Family leave",
            Kind::Other => "Other leave",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Waiting,
    Approved,
    Declined,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Leave {
    id: u64,
    person: u64,
    kind: Kind,
    from: Date,
    to: Date,
    /// Only for a single day.
    half: bool,
    /// Their working days in this time. Public holidays are taken off when counting.
    dates: Vec<Date>,
    note: String,
    status: Status,
    created: u64,
    /// Who decided, and what they wrote.
    decided_by: String,
    answer: String,
}

impl Leave {
    fn is_live(&self) -> bool {
        matches!(self.status, Status::Waiting | Status::Approved)
    }
}

/// Days on top of the yearly ones, or fewer: carried over, or for a part of a year.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Correction {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    person: u64,
    year: i64,
    halves: Halves,
    reason: String,
}

/// A public holiday, or a day the company is closed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DayOff {
    #[serde(default)]
    id: u64,
    date: Date,
    name: String,
}

pub fn create_tables(w: &Writer) -> Result<()> {
    hours::create_table(w)
}

/// Everything needed to count leave.
struct Book {
    people: Vec<Person>,
    leaves: Vec<Leave>,
    corrections: Vec<Correction>,
    days_off: Vec<DayOff>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
struct Balance {
    /// The yearly days with corrections.
    total: Halves,
    approved: Halves,
    waiting: Halves,
    left: Halves,
}

impl Book {
    fn read(r: &Reader) -> Result<Self> {
        Ok(Self { people: r.list(PEOPLE)?, leaves: r.list(LEAVES)?, corrections: r.list(CORRECTIONS)?, days_off: r.list(DAYS_OFF)? })
    }

    fn write(w: &Writer) -> Result<Self> {
        Ok(Self { people: w.list(PEOPLE)?, leaves: w.list(LEAVES)?, corrections: w.list(CORRECTIONS)?, days_off: w.list(DAYS_OFF)? })
    }

    fn person(&self, id: u64) -> Result<&Person> {
        require(self.people.iter().find(|p| p.id == id), "Person")
    }

    fn name(&self, id: u64) -> &str {
        self.people.iter().find(|p| p.id == id).map_or("", |p| &p.name)
    }

    fn day_off(&self, day: Date) -> Option<&DayOff> {
        self.days_off.iter().find(|d| d.date == day)
    }

    /// The person behind an account, while they work here.
    fn of_user(&self, user: u64, today: Date) -> Option<&Person> {
        self.people.iter().find(|p| p.user == Some(user) && !p.has_left(today))
    }

    /// The days that count, in one year or in all.
    fn dates<'a>(&'a self, leave: &'a Leave, year: Option<i64>) -> impl Iterator<Item = Date> + 'a {
        leave.dates.iter().copied().filter(move |d| self.day_off(*d).is_none() && year.is_none_or(|y| d.parts().0 == y))
    }

    fn halves(&self, leave: &Leave, year: Option<i64>) -> Halves {
        self.dates(leave, year).count() as Halves * if leave.half { 1 } else { 2 }
    }

    fn balance(&self, person: &Person, year: i64) -> Balance {
        let sum = |status: Status| -> Halves {
            let theirs = self.leaves.iter().filter(|l| l.person == person.id && l.kind == Kind::Holiday && l.status == status);
            theirs.map(|l| self.halves(l, Some(year))).sum()
        };
        let extra: Halves = self.corrections.iter().filter(|c| c.person == person.id && c.year == year).map(|c| c.halves).sum();
        let (total, approved, waiting) = (person.holiday_halves + extra, sum(Status::Approved), sum(Status::Waiting));
        Balance { total, approved, waiting, left: total - approved - waiting }
    }

    /// Who is away on this day, with the leave that says so.
    fn away(&self, person: u64, day: Date) -> Option<&Leave> {
        self.leaves.iter().find(|l| l.person == person && l.status == Status::Approved && self.dates(l, None).any(|d| d == day))
    }

    /// Nobody decides about their own leave, except an admin.
    fn may_decide(&self, user: &User, person: &Person, today: Date) -> bool {
        if user.role == Role::Admin {
            return true;
        }
        let me = self.of_user(user.id, today).map(|p| p.id);
        me != Some(person.id) && (user.role >= Role::Editor || (me.is_some() && person.leader == me))
    }
}

/// "12", "12.5" or "-0.5".
fn days_text(halves: Halves) -> String {
    let sign = if halves < 0 { "-" } else { "" };
    format!("{sign}{}{}", halves.abs() / 2, if halves % 2 == 0 { "" } else { ".5" })
}

fn parse_days(text: &str, label: &str) -> Result<Halves> {
    let days = text.trim().replace(',', ".").parse::<f64>().ok().filter(|d| d.abs() <= 366.0 && (d * 2.0).fract() == 0.0);
    days.map(|d| (d * 2.0) as Halves).ok_or_else(|| AppError::invalid(format!("{label} must be a number of days, like 25 or 27.5")))
}

/// `id` is 0 for a new person.
fn save_person(app: &App, user: &User, id: u64, new: Person) -> Result<Person> {
    user.need(Role::Editor)?;
    let mut person = Person {
        id, name: required(&new.name, "Name", 100)?, email: email(&new.email)?, phone: text(&new.phone, "Phone", 50)?, job: text(&new.job, "Job", 100)?,
        team: text(&new.team, "Team", 60)?, notes: text(&new.notes, "Notes", 4000)?, ..new
    };
    if person.ended.is_some_and(|end| end < person.started) {
        return Err(AppError::invalid("The last day can't be before the first day"));
    }
    if !(0..=732).contains(&person.holiday_halves) {
        return Err(AppError::invalid("Holiday days must be 0 to 366"));
    }
    if !person.works.contains(&true) {
        return Err(AppError::invalid("Choose at least one working day"));
    }
    app.db.write(|w| {
        let people: Vec<Person> = w.list(PEOPLE)?;
        if let Some(account) = person.user {
            if !is_account(w, account)? {
                return Err(AppError::invalid("This account doesn't exist any more"));
            }
            if let Some(other) = people.iter().find(|p| p.user == Some(account) && p.id != id) {
                return Err(AppError::invalid(format!("This account already belongs to {}", other.name)));
            }
        }
        if person.leader.is_some_and(|l| l == id || people.iter().all(|p| p.id != l)) {
            return Err(AppError::invalid("Choose someone else as leader"));
        }
        if id == 0 {
            person.id = w.next_id(PEOPLE)?;
        } else {
            require(people.iter().find(|p| p.id == id), "Person")?;
        }
        w.put(PEOPLE, person.id, &person)?;
        Ok(person)
    })
}

/// Deletes a person with their leave and hours.
fn remove_person(app: &App, user: &User, id: u64) -> Result<()> {
    user.need(Role::Editor)?;
    app.db.write(|w| {
        require(w.delete(PEOPLE, id)?.then_some(()), "Person")?;
        for leave in w.list::<Leave>(LEAVES)?.iter().filter(|l| l.person == id) {
            w.delete(LEAVES, leave.id)?;
        }
        for correction in w.list::<Correction>(CORRECTIONS)?.iter().filter(|c| c.person == id) {
            w.delete(CORRECTIONS, correction.id)?;
        }
        for mut other in w.list::<Person>(PEOPLE)?.into_iter().filter(|p| p.leader == Some(id)) {
            other.leader = None;
            w.put(PEOPLE, other.id, &other)?;
        }
        hours::remove_all(w, id)
    })
}

#[derive(Debug, Clone, Deserialize)]
struct NewLeave {
    kind: Kind,
    from: Date,
    to: Date,
    #[serde(default)]
    half: bool,
    #[serde(default)]
    note: String,
}

/// Leave for `person`: `None` is the signed-in user asking for themselves.
/// It is approved at once when the user may decide about it.
fn add_leave(app: &App, user: &User, person: Option<u64>, new: NewLeave) -> Result<Leave> {
    if person.is_some() {
        user.need(Role::Editor)?;
    }
    let note = text(&new.note, "Note", 500)?;
    if new.to < new.from {
        return Err(AppError::invalid("The last day can't be before the first day"));
    }
    if new.half && new.from != new.to {
        return Err(AppError::invalid("Half a day works for a single day only"));
    }
    let days: Vec<Date> = (0..).map(|i| new.from.plus_days(i)).take_while(|d| *d <= new.to).take(LONGEST_LEAVE + 1).collect();
    if days.len() > LONGEST_LEAVE {
        return Err(AppError::invalid("Leave can't be longer than two years"));
    }
    let today = Date::today(&app.config);
    let (leave, name) = app.db.write(|w| {
        let book = Book::write(w)?;
        let who = match person {
            Some(id) => book.person(id)?,
            None => book.of_user(user.id, today).ok_or_else(no_record)?,
        };
        if person.is_none() && new.from < today.minus_days(DAYS_BACK) {
            return Err(AppError::invalid("That is too long ago. Please ask your leader to add it"));
        }
        if !who.is_here(new.from) || who.has_left(new.to) {
            return Err(AppError::invalid("That is outside the time they work here"));
        }
        let dates: Vec<Date> = days.into_iter().filter(|d| who.works[d.weekday()]).collect();
        let decides = person.is_some() && book.may_decide(user, who, today);
        let leave = Leave {
            id: w.next_id(LEAVES)?, person: who.id, kind: new.kind, from: new.from, to: new.to, half: new.half, dates, note, created: now_ms(),
            status: if decides { Status::Approved } else { Status::Waiting },
            decided_by: if decides { user.name.clone() } else { String::new() }, answer: String::new(),
        };
        if book.dates(&leave, None).next().is_none() {
            return Err(AppError::invalid("There is no working day in this time"));
        }
        if let Some(other) = book.leaves.iter().find(|l| l.person == who.id && l.is_live() && l.from <= leave.to && l.to >= leave.from) {
            let is_two_halves = other.half && leave.half;
            if !is_two_halves || book.leaves.iter().filter(|l| l.person == who.id && l.is_live() && l.from == leave.from).count() > 1 {
                return Err(AppError::invalid(format!("There is already leave from {} to {}", other.from, other.to)));
            }
        }
        if person.is_none() && leave.kind == Kind::Holiday {
            for year in leave.from.parts().0..=leave.to.parts().0 {
                let (left, wanted) = (book.balance(who, year).left, book.halves(&leave, Some(year)));
                if wanted > left {
                    return Err(AppError::invalid(format!("That is {} days in {year}, and you have {} left", days_text(wanted), days_text(left))));
                }
            }
        }
        w.put(LEAVES, leave.id, &leave)?;
        Ok((leave, who.name.clone()))
    })?;
    if leave.status == Status::Waiting {
        let site = &app.config.server.site;
        let link = if site.is_empty() { String::new() } else { format!("\n{site}/staff") };
        // The kind of leave is private, so it isn't sent.
        alerts::send(app, "leave_requested", format!("{name} asks for leave from {} to {}.{link}", leave.from, leave.to));
    }
    Ok(leave)
}

fn no_record() -> AppError {
    AppError::new(StatusCode::NOT_FOUND, "Your account isn't connected to a staff record yet. Please ask whoever manages the staff list")
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    Approve,
    Decline,
    Cancel,
}

#[derive(Deserialize)]
struct Decision {
    action: Action,
    #[serde(default)]
    answer: String,
}

fn decide(app: &App, user: &User, id: u64, decision: Decision) -> Result<Leave> {
    let answer = text(&decision.answer, "Answer", 500)?;
    let today = Date::today(&app.config);
    app.db.write(|w| {
        let book = Book::write(w)?;
        let mut leave = require(book.leaves.iter().find(|l| l.id == id), "Leave")?.clone();
        let who = book.person(leave.person)?;
        let is_own = book.of_user(user.id, today).is_some_and(|p| p.id == who.id);
        let decides = book.may_decide(user, who, today);
        if !is_own && !decides {
            return Err(AppError::new(StatusCode::FORBIDDEN, "Your role does not allow this"));
        }
        let is_possible = match decision.action {
            Action::Cancel => leave.is_live() && (decides || leave.status == Status::Waiting || leave.from > today),
            _ => leave.status == Status::Waiting,
        };
        if decision.action != Action::Cancel && !decides {
            return Err(AppError::new(StatusCode::FORBIDDEN, "Someone else has to decide about your own leave"));
        }
        if !is_possible {
            return Err(AppError::conflict("This leave can't be changed any more"));
        }
        leave.status = match decision.action {
            Action::Approve => Status::Approved,
            Action::Decline => Status::Declined,
            Action::Cancel => Status::Cancelled,
        };
        (leave.decided_by, leave.answer) = (user.name.clone(), answer);
        w.put(LEAVES, id, &leave)?;
        Ok(leave)
    })
}

fn add_correction(app: &App, user: &User, person: u64, new: Correction) -> Result<Correction> {
    user.need(Role::Editor)?;
    let reason = required(&new.reason, "Reason", 200)?;
    if !(1970..=2999).contains(&new.year) || new.halves == 0 || new.halves.abs() > 732 {
        return Err(AppError::invalid("Enter a year, and more or fewer days"));
    }
    app.db.write(|w| {
        require(w.get::<Person>(PEOPLE, person)?, "Person")?;
        let correction = Correction { id: w.next_id(CORRECTIONS)?, person, reason, ..new };
        w.put(CORRECTIONS, correction.id, &correction)?;
        Ok(correction)
    })
}

/// Returns whose it was.
fn remove_correction(app: &App, user: &User, id: u64) -> Result<u64> {
    user.need(Role::Editor)?;
    app.db.write(|w| {
        let correction: Correction = require(w.get(CORRECTIONS, id)?, "Correction")?;
        w.delete(CORRECTIONS, id)?;
        Ok(correction.person)
    })
}

fn add_day_off(app: &App, user: &User, new: DayOff) -> Result<DayOff> {
    user.need(Role::Editor)?;
    let name = required(&new.name, "Name", 80)?;
    app.db.write(|w| {
        if w.list::<DayOff>(DAYS_OFF)?.iter().any(|d| d.date == new.date) {
            return Err(AppError::invalid("That day is already on the list"));
        }
        let day = DayOff { id: w.next_id(DAYS_OFF)?, name, ..new };
        w.put(DAYS_OFF, day.id, &day)?;
        Ok(day)
    })
}

fn remove_day_off(app: &App, user: &User, id: u64) -> Result<()> {
    user.need(Role::Editor)?;
    app.db.write(|w| require(w.delete(DAYS_OFF, id)?.then_some(()), "Day"))
}

async fn api_list(State(app): State<App>, user: User) -> Result<Json<Vec<Person>>> {
    user.need(Role::Editor)?;
    app.db.read(|r| r.list(PEOPLE)).map(Json)
}

async fn api_show(State(app): State<App>, user: User, Path(id): Path<u64>) -> Result<Json<Value>> {
    user.need(Role::Editor)?;
    let book = app.db.read(Book::read)?;
    overview(&app, &book, book.person(id)?)
}

fn overview(app: &App, book: &Book, person: &Person) -> Result<Json<Value>> {
    let year = Date::today(&app.config).parts().0;
    let leaves: Vec<&Leave> = book.leaves.iter().filter(|l| l.person == person.id).collect();
    Ok(Json(json!({ "person": person, "balance": book.balance(person, year), "leave": leaves })))
}

async fn api_add(State(app): State<App>, user: User, Json(new): Json<Person>) -> Result<Json<Person>> {
    save_person(&app, &user, 0, new).map(Json)
}

async fn api_set(State(app): State<App>, user: User, Path(id): Path<u64>, Json(new): Json<Person>) -> Result<Json<Person>> {
    save_person(&app, &user, id, new).map(Json)
}

async fn api_remove(State(app): State<App>, user: User, Path(id): Path<u64>) -> Result<Json<Value>> {
    remove_person(&app, &user, id)?;
    Ok(Json(json!({ "deleted": id })))
}

async fn api_add_leave(State(app): State<App>, user: User, Path(id): Path<u64>, Json(new): Json<NewLeave>) -> Result<Json<Leave>> {
    add_leave(&app, &user, Some(id), new).map(Json)
}

async fn api_decide(State(app): State<App>, user: User, Path(id): Path<u64>, Json(decision): Json<Decision>) -> Result<Json<Leave>> {
    decide(&app, &user, id, decision).map(Json)
}

async fn api_correct(State(app): State<App>, user: User, Path(id): Path<u64>, Json(new): Json<Correction>) -> Result<Json<Correction>> {
    add_correction(&app, &user, id, new).map(Json)
}

async fn api_remove_correction(State(app): State<App>, user: User, Path(id): Path<u64>) -> Result<Json<Value>> {
    remove_correction(&app, &user, id)?;
    Ok(Json(json!({ "deleted": id })))
}

async fn api_days_off(State(app): State<App>, _: User) -> Result<Json<Vec<DayOff>>> {
    app.db.read(|r| r.list(DAYS_OFF)).map(Json)
}

async fn api_add_day_off(State(app): State<App>, user: User, Json(new): Json<DayOff>) -> Result<Json<DayOff>> {
    add_day_off(&app, &user, new).map(Json)
}

async fn api_remove_day_off(State(app): State<App>, user: User, Path(id): Path<u64>) -> Result<Json<Value>> {
    remove_day_off(&app, &user, id)?;
    Ok(Json(json!({ "deleted": id })))
}

async fn api_mine(State(app): State<App>, user: User) -> Result<Json<Value>> {
    let book = app.db.read(Book::read)?;
    let mut person = book.of_user(user.id, Date::today(&app.config)).ok_or_else(no_record)?.clone();
    // These are for whoever manages the staff list.
    person.notes.clear();
    overview(&app, &book, &person)
}

async fn api_my_leave(State(app): State<App>, user: User, Json(new): Json<NewLeave>) -> Result<Json<Leave>> {
    add_leave(&app, &user, None, new).map(Json)
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/api/staff", get(api_list).post(api_add))
        .route("/api/staff/{id}", get(api_show).put(api_set).delete(api_remove))
        .route("/api/staff/{id}/leave", post(api_add_leave))
        .route("/api/staff/{id}/corrections", post(api_correct))
        .route("/api/staff/leave/{id}", put(api_decide))
        .route("/api/staff/corrections/{id}", delete(api_remove_correction))
        .route("/api/staff/days-off", get(api_days_off).post(api_add_day_off))
        .route("/api/staff/days-off/{id}", delete(api_remove_day_off))
        .route("/api/my-time", get(api_mine))
        .route("/api/my-time/leave", post(api_my_leave))
        .merge(hours::routes())
        .merge(pages::routes())
        .merge(mine::routes())
}
