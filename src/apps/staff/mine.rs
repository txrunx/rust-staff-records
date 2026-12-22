//! "My time": clock in and out, ask for leave, and decide for the own team.

use super::hours::{hours_text, ChosenMonth, Clock, Shift};
use super::pages::{days, leave_form, month_links, requests, shift_table, span, status_badge, LeaveForm};
use super::*;
use crate::clock::clock;
use crate::ui::{error_text, field, heading, stat, Page, PageResult, Visitor};
use axum::extract::Query;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Form;
use maud::{html, Markup};

fn show(app: &App, user: &User, first: Date, typed: &LeaveForm, error: &str) -> PageResult {
    let today = Date::today(&app.config);
    let page = Page { title: "My time", current: "/my-time", refresh_secs: None };
    let book = app.db.read(Book::read)?;
    let Some(me) = book.of_user(user.id, today) else {
        return Ok(page.show(app, user, html! {
            (heading("My time", "", html! {}))
            div class="card empty" { h2 { "Not connected yet" } p class="muted" { (no_record().message) "." } }
        }));
    };
    let (open, shifts) = app.db.read(|r| Ok((hours::current(r, me.id)?, hours::month(app, r, me.id, first)?)))?;
    let balance = book.balance(me, today.parts().0);
    let mut leaves: Vec<&Leave> = book.leaves.iter().filter(|l| l.person == me.id).collect();
    leaves.sort_by_key(|l| std::cmp::Reverse((l.from, l.id)));
    let team: Vec<&Person> = book.people.iter().filter(|p| p.leader == Some(me.id) && !p.has_left(today)).collect();
    let waiting: Vec<&Leave> = book.leaves.iter().filter(|l| l.status == Status::Waiting && team.iter().any(|p| p.id == l.person)).collect();
    let clock_card: Markup = html! { div class="card" {
        @if let Some(shift) = &open {
            h2 { "At work since " (clock(&app.config, shift.start)) }
            form method="post" action="/my-time/clock-out" {
                div class="pair" { (field("Break in minutes", "pause", "0").number(0, 1000)) (field("Note", "note", &shift.note).optional()) }
                button class="btn primary" { "Clock out" }
            }
        } @else {
            h2 { "Not clocked in" }
            form method="post" action="/my-time/clock-in" { (field("Note", "note", "").optional()) button class="btn primary" { "Clock in" } }
        }
        p class="muted small" { br; "Forgot it, or a wrong time? Whoever manages the staff list can correct it." }
    } };
    Ok(page.show(app, user, html! {
        (heading("My time", &me.name, html! {}))
        div class="stats" {
            (stat(&format!("Holiday left in {}", today.parts().0), &days(balance.left)))
            (stat("Approved", &days(balance.approved)))
            (stat("Waiting", &days(balance.waiting)))
        }
        @if !waiting.is_empty() { div class="card" { h2 { "Requests from your team" } (requests(&book, &waiting)) } }
        div class="halves" {
            (clock_card)
            div class="card" { h2 { "Ask for leave" } (error_text(error)) (leave_form("/my-time/leave", typed, "Send request")) }
        }
        @if !leaves.is_empty() { div class="card" { h2 { "My leave" } div class="scroll" { table { tbody { @for l in leaves { tr {
            td {
                p { (l.kind.name()) ", " (span(l)) " (" (days(book.halves(l, None))) ")" } (status_badge(l.status))
                @if !l.answer.is_empty() { p class="small muted" { (l.decided_by) ": " (l.answer) } }
            }
            td class="num" { @if l.status == Status::Waiting || (l.status == Status::Approved && l.from > today) {
                form method="post" action={ "/staff/leave/" (l.id) } { input type="hidden" name="person" value="me"; button class="btn" name="action" value="cancel" { "Cancel" } }
            } }
        } } } } } } }
        @if !team.is_empty() { div class="card" { h2 { "Your team today" } div class="scroll" { table { tbody { @for p in &team { tr {
            td { (p.name) }
            td { @if let Some(l) = book.away(p.id, today) { "Away until " (l.to) } @else { "Not away" } }
            td class="num" { (days(book.balance(p, today.parts().0).left)) " left" }
        } } } } } } }
        div class="card" {
            div class="row between" { (month_links("/my-time", first)) b { (hours_text(shifts.iter().map(Shift::minutes).sum())) } }
            (shift_table(app, &shifts, None))
        }
    }))
}

async fn my_page(State(app): State<App>, Visitor(user): Visitor, Query(chosen): Query<ChosenMonth>) -> PageResult {
    show(&app, &user, chosen.first(&app), &LeaveForm::default(), "")
}

async fn my_leave(State(app): State<App>, Visitor(user): Visitor, Form(form): Form<LeaveForm>) -> PageResult<Response> {
    Ok(match form.read().and_then(|new| add_leave(&app, &user, None, new)) {
        Ok(_) => Redirect::to("/my-time").into_response(),
        Err(e) if e.status == StatusCode::UNPROCESSABLE_ENTITY => (e.status, show(&app, &user, Date::today(&app.config), &form, &e.message)?).into_response(),
        Err(e) => return Err(e.into()),
    })
}

async fn clock_in(State(app): State<App>, Visitor(user): Visitor, Form(form): Form<Clock>) -> PageResult<Redirect> {
    hours::clock(&app, &user, true, &form)?;
    Ok(Redirect::to("/my-time"))
}

async fn clock_out(State(app): State<App>, Visitor(user): Visitor, Form(form): Form<Clock>) -> PageResult<Redirect> {
    hours::clock(&app, &user, false, &form)?;
    Ok(Redirect::to("/my-time"))
}

pub fn routes() -> Router<App> {
    Router::new()
        .route("/my-time", get(my_page))
        .route("/my-time/leave", post(my_leave))
        .route("/my-time/clock-in", post(clock_in))
        .route("/my-time/clock-out", post(clock_out))
}
