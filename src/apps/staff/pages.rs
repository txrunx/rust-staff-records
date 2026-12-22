//! Pages for whoever manages the staff: people, leave, the calendar and hours.

use super::hours::{hours_text, ChosenMonth, NewShift, Shift};
use super::*;
use crate::auth::accounts;
use crate::clock::clock;
use crate::date::MONTHS;
use crate::export::{csv_file, Cell::{Plain, Text}};
use crate::input::select_id;
use crate::ui::{badge, checkbox, confirm, error_text, field, heading, select, stat, textarea, Page, PageResult, Visitor};
use axum::extract::Query;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Form;
use maud::{html, Markup};
use std::collections::HashMap;

pub const MENU: [(&str, &str, Role); 2] = [("/staff", "Staff", Role::Editor), ("/my-time", "My time", Role::Viewer)];
const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

fn page(title: &str) -> Page<'_> {
    Page { title, current: "/staff", refresh_secs: None }
}

/// "3 Jan 2027" or "3 Jan 2027 to 5 Jan 2027".
pub fn span(leave: &Leave) -> String {
    match (leave.from == leave.to, leave.half) {
        (true, true) => format!("{}, half a day", leave.from),
        (true, false) => leave.from.to_string(),
        _ => format!("{} to {}", leave.from, leave.to),
    }
}

pub fn days(halves: Halves) -> String {
    format!("{} {}", days_text(halves), if halves == 2 { "day" } else { "days" })
}

pub fn status_badge(status: Status) -> Markup {
    match status {
        Status::Waiting => badge("retry", "…", "Waiting"),
        Status::Approved => badge("up", "✓", "Approved"),
        Status::Declined => badge("down", "✕", "Declined"),
        Status::Cancelled => badge("", "■", "Cancelled"),
    }
}

/// Requests with what helps to decide: the days left, and who else is away.
pub fn requests(book: &Book, waiting: &[&Leave]) -> Markup {
    html! { @for l in waiting { @if let Ok(person) = book.person(l.person) {
        @let others: Vec<&str> = book.leaves.iter()
            .filter(|o| o.status == Status::Approved && o.person != l.person && o.from <= l.to && o.to >= l.from && book.person(o.person).is_ok_and(|p| p.team == person.team))
            .map(|o| book.name(o.person)).collect();
        div class="request" {
            div {
                p { b { (person.name) } ": " (l.kind.name()) ", " (span(l)) " (" (days(book.halves(l, None))) ")" }
                @if !l.note.is_empty() { p class="pre" { (l.note) } }
                p class="muted small" {
                    @if l.kind == Kind::Holiday { "If approved, they have " (days(book.balance(person, l.from.parts().0).left)) " left in " (l.from.parts().0) ". " }
                    @if others.is_empty() { "Nobody else in the team is away then." } @else { "Also away then: " (others.join(", ")) "." }
                }
            }
            form method="post" action={ "/staff/leave/" (l.id) } class="row" {
                input name="answer" maxlength="500" placeholder="Answer (optional)" aria-label="Answer";
                button class="btn primary" name="action" value="approve" { "Approve" }
                button class="btn" name="action" value="decline" { "Decline" }
            }
        }
    } } }
}

/// The form for new leave. `half` and the dates keep what was typed.
pub fn leave_form(action: &str, typed: &LeaveForm, button: &str) -> Markup {
    let kinds: Vec<(&str, &str)> = Kind::ALL.iter().map(|k| (k.key(), k.name())).collect();
    html! { form method="post" action=(action) {
        (select("Kind", "kind", &kinds, &typed.kind))
        div class="pair" { (field("First day", "from", &typed.from).date()) (field("Last day", "to", &typed.to).date()) }
        (checkbox("Only half a day", "half", !typed.half.is_empty()))
        (field("Note", "note", &typed.note).optional())
        button class="btn primary" { (button) }
    } }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct LeaveForm {
    kind: String,
    from: String,
    to: String,
    half: String,
    note: String,
}

impl LeaveForm {
    pub fn read(&self) -> Result<NewLeave> {
        let day = |text: &str| Date::parse(text).ok_or_else(|| AppError::invalid("Enter the first and the last day"));
        let kind = Kind::ALL.into_iter().find(|k| k.key() == self.kind).ok_or_else(|| AppError::invalid("Choose what kind of leave it is"))?;
        Ok(NewLeave { kind, from: day(&self.from)?, to: day(&self.to)?, half: !self.half.is_empty(), note: self.note.clone() })
    }
}

#[derive(Deserialize)]
struct Filter {
    #[serde(default)]
    show: String,
}

async fn list_page(State(app): State<App>, Visitor(user): Visitor, Query(filter): Query<Filter>) -> PageResult {
    user.need(Role::Editor)?;
    let today = Date::today(&app.config);
    let (book, open) = app.db.read(|r| {
        let book = Book::read(r)?;
        let mut open = HashMap::new();
        for p in book.people.iter().filter(|p| p.is_here(today)) {
            if let Some(shift) = hours::current(r, p.id)? {
                open.insert(p.id, shift);
            }
        }
        Ok((book, open))
    })?;
    let show_former = filter.show == "former";
    let mut people: Vec<&Person> = book.people.iter().filter(|p| p.has_left(today) == show_former).collect();
    people.sort_by_key(|p| (p.team.to_lowercase(), p.name.to_lowercase()));
    let away = book.people.iter().filter(|p| book.away(p.id, today).is_some()).count();
    let waiting: Vec<&Leave> = book.leaves.iter().filter(|l| l.status == Status::Waiting).collect();
    let (own, to_decide): (Vec<&Leave>, Vec<&Leave>) = waiting.iter().partition(|l| book.person(l.person).is_ok_and(|p| !book.may_decide(&user, p, today)));
    let year = today.parts().0;
    let actions = html! { div class="row" {
        a class="btn" href="/staff/calendar" { "Calendar" } a class="btn" href="/staff/hours" { "Hours" } a class="btn" href="/staff/days-off" { "Public holidays" }
        a class="btn primary" href="/staff/new" { "Add a person" }
    } };
    Ok(page("Staff").show(&app, &user, html! {
        (heading("Staff", "People, leave and working hours", actions))
        @if book.people.is_empty() {
            div class="card empty" { h2 { "Nobody here yet" } p class="muted" { "Add the people who work here. With an account of their own, they can clock in and ask for leave themselves." } }
        } @else {
            div class="stats" { (stat("Clocked in now", &open.len().to_string())) (stat("Away today", &away.to_string())) (stat("Requests waiting", &waiting.len().to_string())) }
            @if let Some(day) = book.day_off(today) { p class="lead" { "Today is " (day.name) "." } }
            @if !waiting.is_empty() { div class="card" { h2 { "Leave requests" } (requests(&book, &to_decide))
                @if !own.is_empty() { p class="muted small" { "Someone else has to decide about your own request." } } } }
            div class="row between" { div class="tabs" role="group" aria-label="Which people" {
                a href="/staff" aria-current=[(!show_former).then_some("true")] { "Working here" }
                a href="/staff?show=former" aria-current=[show_former.then_some("true")] { "Former" }
            } a class="btn" href={ "/staff/leave.csv?year=" (year) } { "Leave as spreadsheet (CSV)" } }
            div class="card scroll" { @if people.is_empty() { p class="muted" { "Nobody." } } @else { table {
                thead { tr { th { "Name" } th { "Team" } th { "Today" } th class="num" { "Holiday left " (year) } } }
                tbody { @for p in people { tr {
                    td { a href={ "/staff/" (p.id) } { (p.name) } @if !p.job.is_empty() { div class="muted small" { (p.job) } } }
                    td { (p.team) }
                    td { @if let Some(end) = p.ended.filter(|_| show_former) { "Left " (end) }
                        @else if let Some(leave) = book.away(p.id, today) { (badge("retry", "–", leave.kind.name())) }
                        @else if let Some(shift) = open.get(&p.id) { (badge("up", "✓", &format!("Since {}", clock(&app.config, shift.start)))) }
                        @else if p.started > today { "Starts " (p.started) }
                        @else { span class="muted" { "Not clocked in" } } }
                    td class="num" { @if p.started <= today { (days(book.balance(p, year).left)) } }
                } } }
            } } }
        }
    }))
}

fn person_page(app: &App, user: &User, id: u64, typed: &LeaveForm, error: &str) -> PageResult {
    user.need(Role::Editor)?;
    let today = Date::today(&app.config);
    let (book, accounts) = app.db.read(|r| Ok((Book::read(r)?, accounts(r)?)))?;
    let p = book.person(id)?;
    let here = format!("/staff/{id}");
    let years = [today.parts().0, today.parts().0 + 1];
    let account = p.user.and_then(|u| accounts.iter().find(|a| a.0 == u)).map_or("None, so they can't clock in", |a| &a.1);
    let mut leaves: Vec<&Leave> = book.leaves.iter().filter(|l| l.person == id).collect();
    leaves.sort_by_key(|l| std::cmp::Reverse((l.from, l.id)));
    let works: Vec<&str> = WEEKDAYS.iter().zip(p.works).filter(|d| d.1).map(|d| *d.0).collect();
    let actions = html! { div class="row" { a class="btn" href={ (here) "/hours" } { "Hours" } a class="btn" href={ (here) "/edit" } { "Edit" } } };
    let decides = book.may_decide(user, p, today);
    Ok(page(&p.name).show(app, user, html! {
        (heading(&p.name, &p.job, actions))
        div class="stats" { @for year in years { @let b = book.balance(p, year); div class="card" {
            p class="muted small" { "Holiday left in " (year) } p class="stat" { (days(b.left)) }
            p class="muted small" { (days_text(b.total)) " in total, " (days_text(b.approved)) " approved, " (days_text(b.waiting)) " waiting" }
        } } }
        div class="beside" {
            div {
                div class="card" { h2 { "Leave" }
                    @if leaves.is_empty() { p class="muted" { "None yet." } }
                    @else { div class="scroll" { table { tbody { @for l in leaves { tr {
                        td { (l.kind.name()) ", " (span(l)) @if !l.note.is_empty() { p class="small muted" { (l.note) } }
                            @if !l.decided_by.is_empty() { p class="small muted" { (l.decided_by) @if !l.answer.is_empty() { ": " (l.answer) } } }
                            @if l.is_live() && decides { form method="post" action={ "/staff/leave/" (l.id) } class="row small" {
                                input type="hidden" name="person" value=(id);
                                @if l.status == Status::Waiting { button class="link" name="action" value="approve" { "Approve" } button class="link" name="action" value="decline" { "Decline" } }
                                button class="link" name="action" value="cancel" { "Cancel" }
                            } }
                        }
                        td class="num" { (days(book.halves(l, None))) }
                        td { (status_badge(l.status)) }
                    } } } } } }
                }
                div class="card" { h2 { "Add leave" }
                    (error_text(error))
                    (leave_form(&format!("{here}/leave"), typed, if decides { "Add as approved" } else { "Ask for it" }))
                }
            }
            div {
                div class="card" { dl class="facts" {
                    @if !p.team.is_empty() { dt { "Team" } dd { (p.team) } }
                    @if let Some(leader) = p.leader { dt { "Leader" } dd { (book.name(leader)) } }
                    @if !p.email.is_empty() { dt { "Email" } dd { (p.email) } }
                    @if !p.phone.is_empty() { dt { "Phone" } dd { (p.phone) } }
                    dt { "Works" } dd { (works.join(", ")) }
                    dt { "First day" } dd { (p.started) }
                    @if let Some(end) = p.ended { dt { "Last day" } dd { (end) } }
                    dt { "Account" } dd { (account) }
                } @if !p.notes.is_empty() { br; p class="pre small" { (p.notes) } } }
                div class="card" { h2 { "Corrections" } p class="muted small" { "Days on top of the yearly " (days_text(p.holiday_halves)) ", or fewer. Use it for days carried over, or for a first year that isn't full." } br;
                    @for c in book.corrections.iter().filter(|c| c.person == id) {
                        form method="post" action={ "/staff/corrections/" (c.id) "/delete" } { p { b { @if c.halves > 0 { "+" } (days_text(c.halves)) } " in " (c.year) ": " (c.reason) " " button class="link" { "Delete" } } }
                    }
                    details { summary { "Add a correction" } form method="post" action={ (here) "/corrections" } {
                        div class="pair" { (field("Year", "year", &years[0].to_string()).number(1970, 2999)) (field("Days", "days", "").hint("Like 3 or -4.5")) }
                        (field("Reason", "reason", "")) button class="btn" { "Add" }
                    } }
                }
            }
        }
    }))
}

async fn show_page(State(app): State<App>, Visitor(user): Visitor, Path(id): Path<u64>) -> PageResult {
    person_page(&app, &user, id, &LeaveForm::default(), "")
}

async fn leave_send(State(app): State<App>, Visitor(user): Visitor, Path(id): Path<u64>, Form(form): Form<LeaveForm>) -> PageResult<Response> {
    Ok(match form.read().and_then(|new| add_leave(&app, &user, Some(id), new)) {
        Ok(_) => Redirect::to(&format!("/staff/{id}")).into_response(),
        Err(e) if e.status == StatusCode::UNPROCESSABLE_ENTITY => (e.status, person_page(&app, &user, id, &form, &e.message)?).into_response(),
        Err(e) => return Err(e.into()),
    })
}

#[derive(Deserialize)]
struct DecisionForm {
    #[serde(flatten)]
    decision: Decision,
    /// The person page it was sent from.
    #[serde(default)]
    person: String,
}

async fn decide_send(State(app): State<App>, Visitor(user): Visitor, Path(id): Path<u64>, Form(form): Form<DecisionForm>) -> PageResult<Redirect> {
    decide(&app, &user, id, form.decision)?;
    Ok(match form.person.parse::<u64>() {
        Ok(person) => Redirect::to(&format!("/staff/{person}")),
        _ if form.person == "me" || user.role < Role::Editor => Redirect::to("/my-time"),
        _ => Redirect::to("/staff"),
    })
}

#[derive(Deserialize)]
struct CorrectionForm {
    year: i64,
    days: String,
    reason: String,
}

async fn correction_send(State(app): State<App>, Visitor(user): Visitor, Path(id): Path<u64>, Form(form): Form<CorrectionForm>) -> PageResult<Redirect> {
    add_correction(&app, &user, id, Correction { id: 0, person: id, year: form.year, halves: parse_days(&form.days, "Days")?, reason: form.reason })?;
    Ok(Redirect::to(&format!("/staff/{id}")))
}

async fn correction_delete(State(app): State<App>, Visitor(user): Visitor, Path(id): Path<u64>) -> PageResult<Redirect> {
    let person = remove_correction(&app, &user, id)?;
    Ok(Redirect::to(&format!("/staff/{person}")))
}

/// What was typed into the form for a person.
type Typed = HashMap<String, String>;

fn typed_person(p: &Person) -> Typed {
    let id = |id: Option<u64>| id.unwrap_or(0).to_string();
    let mut typed: Typed = [
        ("name", p.name.clone()), ("email", p.email.clone()), ("phone", p.phone.clone()), ("job", p.job.clone()), ("team", p.team.clone()), ("notes", p.notes.clone()),
        ("started", p.started.iso()), ("ended", p.ended.map_or_else(String::new, Date::iso)), ("user", id(p.user)), ("leader", id(p.leader)), ("holiday", days_text(p.holiday_halves)),
    ].map(|(k, v)| (k.to_owned(), v)).into();
    typed.extend((0..7).filter(|i| p.works[*i]).map(|i| (WEEKDAYS[i].to_owned(), "on".to_owned())));
    typed
}

fn read_person(typed: &Typed) -> Result<Person> {
    let get = |key: &str| typed.get(key).map_or("", String::as_str);
    let id = |key: &str| get(key).parse::<u64>().ok().filter(|id| *id != 0);
    let text = |key: &str| get(key).to_owned();
    Ok(Person {
        id: 0, name: text("name"), email: text("email"), phone: text("phone"), job: text("job"), team: text("team"), notes: text("notes"),
        started: crate::input::date(get("started"), "First day")?.ok_or_else(|| AppError::invalid("Enter the first day"))?,
        ended: crate::input::date(get("ended"), "Last day")?, user: id("user"), leader: id("leader"), holiday_halves: parse_days(get("holiday"), "Holiday")?,
        works: WEEKDAYS.map(|d| typed.contains_key(d)),
    })
}

/// `id` is 0 for a new person.
fn person_form(app: &App, user: &User, id: u64, typed: &Typed, error: &str) -> PageResult {
    user.need(Role::Editor)?;
    let (people, accounts) = app.db.read(|r| Ok((r.list::<Person>(PEOPLE)?, accounts(r)?)))?;
    let get = |key: &str| typed.get(key).map_or("", String::as_str);
    let title = if id == 0 { "Add a person" } else { "Edit person" };
    let leaders: Vec<(u64, String)> = people.iter().filter(|p| p.id != id).map(|p| (p.id, p.name.clone())).collect();
    let free: Vec<(u64, String)> = accounts.into_iter().filter(|a| people.iter().all(|p| p.id == id || p.user != Some(a.0))).collect();
    let back = if id == 0 { "/staff".to_owned() } else { format!("/staff/{id}") };
    let delete = html! { @if id != 0 { a class="btn danger" href={ (back) "/delete" } { "Delete" } } };
    Ok(page(title).show(app, user, html! {
        (heading(title, "", delete))
        form method="post" class="card narrow" {
            (field("Name", "name", get("name")))
            div class="pair" { (field("Job", "job", get("job")).optional()) (field("Team", "team", get("team")).optional()) }
            div class="pair" { (field("Email", "email", get("email")).email().optional()) (field("Phone", "phone", get("phone")).optional()) }
            div class="pair" { (field("First day", "started", get("started")).date()) (field("Last day, if they leave", "ended", get("ended")).date().optional()) }
            (field("Paid holiday for a full year, in days", "holiday", get("holiday")).hint("Half days work too, like 27.5"))
            fieldset class="week" { legend { "Working days" } @for day in WEEKDAYS { (checkbox(day, day, typed.contains_key(day))) } }
            (select_id("Leader, who decides about their leave", "leader", "Nobody, whoever manages the staff list decides", &leaders, get("leader").parse().unwrap_or(0)))
            (select_id("Their account, to clock in and ask for leave", "user", "None", &free, get("user").parse().unwrap_or(0)))
            @if user.role == Role::Admin { p class="muted small" { "You can make accounts under " a href="/users" { "Users" } ". The viewer role is enough." } br; }
            (textarea("Notes", "notes", get("notes"), "They don't see these (optional)"))
            (error_text(error))
            div class="row" { button class="btn primary" { "Save" } a class="btn" href=(back) { "Cancel" } }
        }
    }))
}

fn person_saved(app: &App, user: &User, id: u64, typed: &Typed) -> PageResult<Response> {
    Ok(match read_person(typed).and_then(|p| save_person(app, user, id, p)) {
        Ok(p) => Redirect::to(&format!("/staff/{}", p.id)).into_response(),
        Err(e) if e.status == StatusCode::UNPROCESSABLE_ENTITY => (e.status, person_form(app, user, id, typed, &e.message)?).into_response(),
        Err(e) => return Err(e.into()),
    })
}

async fn new_page(State(app): State<App>, Visitor(user): Visitor) -> PageResult {
    let mut typed: Typed = WEEKDAYS[..5].iter().map(|d| (d.to_string(), "on".to_owned())).collect();
    typed.insert("started".into(), Date::today(&app.config).iso());
    person_form(&app, &user, 0, &typed, "")
}

async fn new_send(State(app): State<App>, Visitor(user): Visitor, Form(typed): Form<Typed>) -> PageResult<Response> {
    person_saved(&app, &user, 0, &typed)
}

fn load_person(app: &App, user: &User, id: u64) -> Result<Person> {
    user.need(Role::Editor)?;
    app.db.read(|r| require(r.get(PEOPLE, id)?, "Person"))
}

async fn edit_page(State(app): State<App>, Visitor(user): Visitor, Path(id): Path<u64>) -> PageResult {
    person_form(&app, &user, id, &typed_person(&load_person(&app, &user, id)?), "")
}

async fn edit_send(State(app): State<App>, Visitor(user): Visitor, Path(id): Path<u64>, Form(typed): Form<Typed>) -> PageResult<Response> {
    person_saved(&app, &user, id, &typed)
}

async fn delete_page(State(app): State<App>, Visitor(user): Visitor, Path(id): Path<u64>) -> PageResult {
    let person = load_person(&app, &user, id)?;
    let text = "Their leave and hours are deleted too. This can't be undone. If they only leave the company, set their last day instead, because you may have to keep these records for some years.";
    Ok(page("Delete person").show(&app, &user, confirm(&format!("Delete {}?", person.name), text, "Delete", &format!("/staff/{id}/edit"))))
}

async fn delete_send(State(app): State<App>, Visitor(user): Visitor, Path(id): Path<u64>) -> PageResult<Redirect> {
    remove_person(&app, &user, id)?;
    Ok(Redirect::to("/staff"))
}

/// Links to the months around `first`.
pub fn month_links(path: &str, first: Date) -> Markup {
    let key = |d: Date| d.iso()[..7].to_owned();
    let (year, month, _) = first.parts();
    html! { div class="row" {
        a class="btn" href={ (path) "?month=" (key(first.minus_days(1))) } aria-label="Month before" { "←" }
        b { (MONTHS[month - 1]) " " (year) }
        a class="btn" href={ (path) "?month=" (key(first.plus_days(31))) } aria-label="Month after" { "→" }
    } }
}

async fn calendar_page(State(app): State<App>, Visitor(user): Visitor, Query(chosen): Query<ChosenMonth>) -> PageResult {
    user.need(Role::Editor)?;
    let book = app.db.read(Book::read)?;
    let (first, today) = (chosen.first(&app), Date::today(&app.config));
    let days: Vec<Date> = (0..31).map(|i| first.plus_days(i)).filter(|d| d.same_month(first)).collect();
    let last = days[days.len() - 1];
    let mut people: Vec<&Person> = book.people.iter().filter(|p| p.started <= last && !p.has_left(first)).collect();
    people.sort_by_key(|p| (p.team.to_lowercase(), p.name.to_lowercase()));
    let cell = |p: &Person, day: Date| {
        let leave = book.leaves.iter().find(|l| l.person == p.id && l.is_live() && book.dates(l, None).any(|d| d == day));
        match leave {
            Some(l) => {
                let waits = l.status == Status::Waiting;
                let title = format!("{}, {}{}", p.name, l.kind.name(), if waits { ", waiting" } else { "" });
                html! { td class=(if waits { "asked".to_owned() } else { format!("is-{}", l.kind.key()) }) title=(title) { @if l.half { "½" } @else { (l.kind.name()[..1]) } @if waits { "?" } } }
            }
            None => html! { td class=[(!p.works[day.weekday()] || !p.is_here(day) || book.day_off(day).is_some()).then_some("free")] {} },
        }
    };
    Ok(page("Leave calendar").show(&app, &user, html! {
        (heading("Leave calendar", "Who is away when", html! { a class="btn" href="/staff" { "Back to staff" } }))
        div class="card" {
            div class="row between" { (month_links("/staff/calendar", first)) }
            @if people.is_empty() { p class="muted" { "Nobody works here in this month." } }
            @else { div class="scroll" { table class="month" {
                thead { tr { th { "Name" } @for d in &days { th class=[(*d == today).then_some("today")] title=[book.day_off(*d).map(|o| &o.name)] { (d.parts().2) div { (&WEEKDAYS[d.weekday()][..1]) } } } } }
                tbody { @for p in &people { tr { th scope="row" { a href={ "/staff/" (p.id) } { (p.name) } } @for d in &days { (cell(p, *d)) } } } }
            } } }
            p class="muted small" { br; @for k in Kind::ALL { (k.name()[..1]) " = " (k.name()) ", " } "½ = half a day, ? = not decided yet. Grey days are free." }
            @for d in &book.days_off { @if d.date.same_month(first) { p class="muted small" { (d.date) ": " (d.name) } } }
        }
    }))
}

fn days_off_list(app: &App, user: &User, typed: (&str, &str), error: &str) -> PageResult {
    user.need(Role::Editor)?;
    let mut all: Vec<DayOff> = app.db.read(|r| r.list(DAYS_OFF))?;
    all.sort_by_key(|d| std::cmp::Reverse(d.date));
    Ok(page("Public holidays").show(app, user, html! {
        (heading("Public holidays", "Days when nobody works. They don't use up anyone's holiday", html! { a class="btn" href="/staff" { "Back to staff" } }))
        form method="post" class="card narrow" {
            (error_text(error))
            div class="pair" { (field("Date", "date", typed.0).date()) (field("Name", "name", typed.1)) }
            button class="btn primary" { "Add" }
        }
        @if !all.is_empty() { div class="card scroll narrow" { table { tbody { @for d in &all { tr {
            td { (WEEKDAYS[d.date.weekday()]) ", " (d.date) } td { (d.name) }
            td { form method="post" action={ "/staff/days-off/" (d.id) "/delete" } { button class="btn" aria-label={ "Delete " (d.name) } { "Delete" } } }
        } } } } } }
    }))
}

async fn days_off_page(State(app): State<App>, Visitor(user): Visitor) -> PageResult {
    days_off_list(&app, &user, ("", ""), "")
}

#[derive(Deserialize)]
struct DayOffForm {
    date: String,
    name: String,
}

async fn day_off_send(State(app): State<App>, Visitor(user): Visitor, Form(form): Form<DayOffForm>) -> PageResult<Response> {
    let date = Date::parse(&form.date).ok_or_else(|| AppError::invalid("Enter a valid date"));
    Ok(match date.and_then(|date| add_day_off(&app, &user, DayOff { id: 0, date, name: form.name.clone() })) {
        Ok(_) => Redirect::to("/staff/days-off").into_response(),
        Err(e) if e.status == StatusCode::UNPROCESSABLE_ENTITY => (e.status, days_off_list(&app, &user, (&form.date, &form.name), &e.message)?).into_response(),
        Err(e) => return Err(e.into()),
    })
}

async fn day_off_delete(State(app): State<App>, Visitor(user): Visitor, Path(id): Path<u64>) -> PageResult<Redirect> {
    remove_day_off(&app, &user, id)?;
    Ok(Redirect::to("/staff/days-off"))
}

/// The hours of one month. `edit` is where the links to change them go.
pub fn shift_table(app: &App, shifts: &[Shift], edit: Option<&str>) -> Markup {
    let now = now_ms();
    html! { @if shifts.is_empty() { p class="muted" { "No hours in this month." } } @else { div class="scroll" { table class="shifts" {
        thead { tr { th { "Day" } th { "From" } th { "To" } th class="num" { "Break" } th class="num" { "Worked" } th { "Note" } @if edit.is_some() { th {} } } }
        tbody { @for s in shifts { @let day = Date::at(&app.config, s.start); tr {
            td { (WEEKDAYS[day.weekday()]) ", " (day) }
            td { (clock(&app.config, s.start)) }
            td { @if let Some(end) = s.end { (clock(&app.config, end)) } @else if s.is_open(now) { (badge("up", "✓", "Now")) } @else { (badge("down", "!", "Missing")) } }
            td class="num" { @if s.pause > 0 { (s.pause) " min" } }
            td class="num" { @if s.end.is_some() { (hours_text(s.minutes())) } }
            td { (s.note) @if !s.changed_by.is_empty() { p class="muted small" { "Entered by " (s.changed_by) } } }
            @if let Some(path) = edit { td { a href={ (path) "/" (s.start) } { "Edit" } } }
        } } }
    } } } }
}

fn total(shifts: &[Shift]) -> String {
    hours_text(shifts.iter().map(Shift::minutes).sum())
}

async fn all_hours_page(State(app): State<App>, Visitor(user): Visitor, Query(chosen): Query<ChosenMonth>) -> PageResult {
    user.need(Role::Editor)?;
    let first = chosen.first(&app);
    let rows = app.db.read(|r| {
        let people: Vec<Person> = r.list(PEOPLE)?;
        people.into_iter().map(|p| Ok((hours::month(&app, r, p.id, first)?, p))).collect::<Result<Vec<_>>>()
    })?;
    let now = now_ms();
    let mut rows: Vec<_> = rows.into_iter().filter(|(shifts, p)| !shifts.is_empty() || p.is_here(first.plus_days(27))).collect();
    rows.sort_by_key(|(_, p)| p.name.to_lowercase());
    let month = first.iso()[..7].to_owned();
    Ok(page("Hours").show(&app, &user, html! {
        (heading("Hours", "What everyone worked", html! { a class="btn" href="/staff" { "Back to staff" } }))
        div class="card" {
            div class="row between" { (month_links("/staff/hours", first)) a class="btn" href={ "/staff/hours.csv?month=" (month) } { "Download as spreadsheet (CSV)" } }
            div class="scroll" { table {
                thead { tr { th { "Name" } th class="num" { "Days" } th class="num" { "Worked" } th { "To check" } } }
                tbody { @for (shifts, p) in &rows {
                    @let mut days: Vec<Date> = shifts.iter().map(|s| Date::at(&app.config, s.start)).collect();
                    @let forgotten = shifts.iter().filter(|s| s.is_forgotten(now)).count();
                    tr {
                        td { a href={ "/staff/" (p.id) "/hours?month=" (month) } { (p.name) } }
                        td class="num" { ({ days.dedup(); days.len() }) }
                        td class="num" { (total(shifts)) }
                        td { @if forgotten > 0 { (badge("down", "!", &format!("{forgotten} without an end"))) } }
                    }
                } }
            } }
        }
    }))
}

fn hours_list(app: &App, user: &User, id: u64, first: Date, typed: &ShiftForm, error: &str) -> PageResult {
    let person = load_person(app, user, id)?;
    let shifts = app.db.read(|r| hours::month(app, r, id, first))?;
    let here = format!("/staff/{id}/hours");
    let title = format!("Hours of {}", person.name);
    Ok(page(&title).show(app, user, html! {
        (heading(&title, "", html! { a class="btn" href={ "/staff/" (id) } { "Back to " (person.name) } }))
        div class="card" {
            div class="row between" { (month_links(&here, first)) b { (total(&shifts)) } }
            (shift_table(app, &shifts, Some(&here)))
        }
        div class="card narrow" { h2 { "Add hours" } (shift_form(&here, typed, error)) }
    }))
}

fn shift_form(action: &str, typed: &ShiftForm, error: &str) -> Markup {
    html! { form method="post" action=(action) {
        (field("Date", "date", &typed.date).date())
        div class="pair" { (field("From", "start", &typed.start).hint("Like 08:30")) (field("To", "end", &typed.end).hint("Earlier than the start is the next day")) }
        div class="pair" { (field("Break in minutes", "pause", &typed.pause).number(0, 1000)) (field("Note", "note", &typed.note).optional()) }
        (error_text(error))
        button class="btn primary" { "Save" }
    } }
}

#[derive(Deserialize)]
struct ShiftForm {
    date: String,
    start: String,
    end: String,
    pause: String,
    note: String,
}

impl ShiftForm {
    fn empty() -> Self {
        Self { date: String::new(), start: String::new(), end: String::new(), pause: "0".into(), note: String::new() }
    }

    fn read(&self) -> Result<NewShift> {
        let pause = self.pause.trim().parse().map_err(|_| AppError::invalid("The break must be a number of minutes"))?;
        Ok(NewShift { date: self.date.clone(), start: self.start.clone(), end: self.end.clone(), pause, note: self.note.clone() })
    }
}

async fn hours_page(State(app): State<App>, Visitor(user): Visitor, Path(id): Path<u64>, Query(chosen): Query<ChosenMonth>) -> PageResult {
    hours_list(&app, &user, id, chosen.first(&app), &ShiftForm::empty(), "")
}

/// Back to the month of the hours that were saved.
fn to_month(app: &App, id: u64, start: u64) -> Redirect {
    Redirect::to(&format!("/staff/{id}/hours?month={}", &Date::at(&app.config, start).iso()[..7]))
}

async fn shift_send(State(app): State<App>, Visitor(user): Visitor, Path(id): Path<u64>, Form(form): Form<ShiftForm>) -> PageResult<Response> {
    Ok(match form.read().and_then(|new| hours::save(&app, &user, id, None, &new)) {
        Ok(shift) => to_month(&app, id, shift.start).into_response(),
        Err(e) if e.status == StatusCode::UNPROCESSABLE_ENTITY => {
            let first = Date::parse(&form.date).unwrap_or_else(|| Date::today(&app.config)).month_start();
            (e.status, hours_list(&app, &user, id, first, &form, &e.message)?).into_response()
        }
        Err(e) => return Err(e.into()),
    })
}

fn shift_edit(app: &App, user: &User, id: u64, start: u64, typed: Option<&ShiftForm>, error: &str) -> PageResult {
    let person = load_person(app, user, id)?;
    let shift = require(app.db.read(|r| hours::shifts(r, id, start, start + 1))?.pop(), "Shift")?;
    let saved = ShiftForm {
        date: Date::at(&app.config, start).iso(), start: clock(&app.config, start), end: shift.end.map_or_else(String::new, |end| clock(&app.config, end)),
        pause: shift.pause.to_string(), note: shift.note.clone(),
    };
    let here = format!("/staff/{id}/hours/{start}");
    Ok(page("Edit hours").show(app, user, html! {
        (heading("Edit hours", &person.name, html! { a class="btn" href={ "/staff/" (id) "/hours?month=" (saved.date[..7]) } { "Back" } }))
        div class="card narrow" { (shift_form(&here, typed.unwrap_or(&saved), error)) }
        form method="post" action={ (here) "/delete" } { button class="btn danger" { "Delete these hours" } }
    }))
}

async fn shift_page(State(app): State<App>, Visitor(user): Visitor, Path((id, start)): Path<(u64, u64)>) -> PageResult {
    shift_edit(&app, &user, id, start, None, "")
}

async fn shift_edit_send(State(app): State<App>, Visitor(user): Visitor, Path((id, start)): Path<(u64, u64)>, Form(form): Form<ShiftForm>) -> PageResult<Response> {
    Ok(match form.read().and_then(|new| hours::save(&app, &user, id, Some(start), &new)) {
        Ok(shift) => to_month(&app, id, shift.start).into_response(),
        Err(e) if e.status == StatusCode::UNPROCESSABLE_ENTITY => (e.status, shift_edit(&app, &user, id, start, Some(&form), &e.message)?).into_response(),
        Err(e) => return Err(e.into()),
    })
}

async fn shift_delete(State(app): State<App>, Visitor(user): Visitor, Path((id, start)): Path<(u64, u64)>) -> PageResult<Redirect> {
    hours::remove(&app, &user, id, start)?;
    Ok(to_month(&app, id, start))
}

async fn hours_csv(State(app): State<App>, Visitor(user): Visitor, Query(chosen): Query<ChosenMonth>) -> PageResult<Response> {
    user.need(Role::Editor)?;
    let first = chosen.first(&app);
    let rows = app.db.read(|r| {
        let mut rows = Vec::new();
        for p in r.list::<Person>(PEOPLE)? {
            rows.extend(hours::month(&app, r, p.id, first)?.into_iter().map(|s| (p.name.clone(), s)));
        }
        Ok(rows)
    })?;
    let config = &app.config;
    Ok(csv_file(&format!("hours-{}.csv", &first.iso()[..7]), "Name,Date,From,To,Break minutes,Worked minutes,Note", rows.iter().map(|(name, s)| vec![
        Text(name), Plain(Date::at(config, s.start).iso()), Plain(clock(config, s.start)), Plain(s.end.map_or_else(String::new, |e| clock(config, e))),
        Plain(s.pause.to_string()), Plain(s.minutes().to_string()), Text(&s.note),
    ])))
}

#[derive(Deserialize)]
struct ChosenYear {
    year: i64,
}

async fn leave_csv(State(app): State<App>, Visitor(user): Visitor, Query(chosen): Query<ChosenYear>) -> PageResult<Response> {
    user.need(Role::Editor)?;
    let book = app.db.read(Book::read)?;
    let rows = book.leaves.iter().filter(|l| (l.from.parts().0..=l.to.parts().0).contains(&chosen.year)).map(|l| vec![
        Text(book.name(l.person)), Plain(l.kind.name().into()), Plain(l.from.iso()), Plain(l.to.iso()), Plain(days_text(book.halves(l, Some(chosen.year)))),
        Plain(format!("{:?}", l.status)), Text(&l.note), Text(&l.decided_by),
    ]);
    Ok(csv_file(&format!("leave-{}.csv", chosen.year), &format!("Name,Kind,From,To,Days in {},Status,Note,Decided by", chosen.year), rows))
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/staff", get(list_page))
        .route("/staff/new", get(new_page).post(new_send))
        .route("/staff/calendar", get(calendar_page))
        .route("/staff/hours", get(all_hours_page))
        .route("/staff/hours.csv", get(hours_csv))
        .route("/staff/leave.csv", get(leave_csv))
        .route("/staff/days-off", get(days_off_page).post(day_off_send))
        .route("/staff/days-off/{id}/delete", post(day_off_delete))
        .route("/staff/leave/{id}", post(decide_send))
        .route("/staff/corrections/{id}/delete", post(correction_delete))
        .route("/staff/{id}", get(show_page))
        .route("/staff/{id}/edit", get(edit_page).post(edit_send))
        .route("/staff/{id}/delete", get(delete_page).post(delete_send))
        .route("/staff/{id}/leave", post(leave_send))
        .route("/staff/{id}/corrections", post(correction_send))
        .route("/staff/{id}/hours", get(hours_page).post(shift_send))
        .route("/staff/{id}/hours/{start}", get(shift_page).post(shift_edit_send))
        .route("/staff/{id}/hours/{start}/delete", post(shift_delete))
}
