use super::hours::{self, NewShift, Shift};
use super::Date;
use crate::now_ms;
use crate::tests::{server_with, Server};
use reqwest::Method;
use serde_json::{json, Value};

/// Ann is the admin. Eve (person 1) has a viewer account, and Tom (person 2) leads her.
struct Setup { s: Server, admin: String, eve: String }

impl Setup {
    async fn new() -> Self {
        let s = server_with("").await;
        let admin = s.setup().await;
        let eve = s.add_user(&admin, "viewer").await;
        let t = Self { s, admin, eve };
        t.person("Eve", json!({ "user": 2 })).await;
        t.person("Tom", json!({})).await;
        t
    }

    fn details(name: &str, more: Value) -> Value {
        let mut person = json!({ "name": name, "team": "Shop", "started": "2020-01-01", "holiday_halves": 50, "works": [true, true, true, true, true, false, false] });
        person.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        person
    }

    async fn person(&self, name: &str, more: Value) -> u16 {
        self.post(&self.admin, "/api/staff", Self::details(name, more)).await.0
    }

    /// An editor who is a person too, with Tom's record.
    async fn tom(&self, role: &str) -> String {
        let body = json!({ "name": "Tom", "email": "tom@example.com", "role": role, "password": "correct horse battery" });
        self.post(&self.admin, "/api/users", body).await;
        self.s.call(&self.admin, Method::PUT, "/api/staff/2", Self::details("Tom", json!({ "user": 3 }))).await;
        self.s.call(&self.admin, Method::PUT, "/api/staff/1", Self::details("Eve", json!({ "user": 2, "leader": 2 }))).await;
        self.s.login("tom@example.com", "correct horse battery").await.1
    }

    async fn post(&self, cookie: &str, path: &str, body: Value) -> (u16, Value) {
        let (status, answer, _) = self.s.call(cookie, Method::POST, path, body).await;
        (status, answer)
    }

    async fn ask(&self, cookie: &str, from: &str, to: &str) -> (u16, Value) {
        self.post(cookie, "/api/my-time/leave", json!({ "kind": "holiday", "from": from, "to": to })).await
    }

    async fn decide(&self, cookie: &str, id: u64, action: &str) -> u16 {
        self.s.call(cookie, Method::PUT, &format!("/api/staff/leave/{id}"), json!({ "action": action })).await.0
    }

    async fn add(&self, person: u64, kind: &str, from: &str, to: &str) -> (u16, Value) {
        self.post(&self.admin, &format!("/api/staff/{person}/leave"), json!({ "kind": kind, "from": from, "to": to })).await
    }

    async fn days(&self, leave: &Value) -> usize {
        leave["dates"].as_array().unwrap().len()
    }

    async fn left(&self) -> i64 {
        self.s.call(&self.eve, Method::GET, "/api/my-time", Value::Null).await.1["balance"]["left"].as_i64().unwrap()
    }

    /// The first Monday after the next new year, so the days are always ahead.
    fn monday(&self) -> Date {
        let year = Date::today(&self.s.app.config).parts().0;
        let first = Date::parse(&format!("{}-01-01", year + 1)).unwrap();
        first.plus_days((7 - first.weekday() as u32) % 7)
    }

    fn shift(&self, start: &str, end: &str, pause: u32) -> NewShift {
        NewShift { date: Date::today(&self.s.app.config).minus_days(3).iso(), start: start.into(), end: end.into(), pause, note: String::new() }
    }

    async fn work(&self, start: &str, end: &str, pause: u32) -> (u16, Value) {
        let s = self.shift(start, end, pause);
        self.post(&self.admin, "/api/staff/1/shifts", json!({ "date": s.date, "start": s.start, "end": s.end, "pause": s.pause })).await
    }
}

#[tokio::test]
async fn weekends_do_not_use_up_holiday() {
    let t = Setup::new().await;
    let leave = t.add(1, "holiday", "2025-06-02", "2025-06-15").await.1;
    assert_eq!(t.days(&leave).await, 10);
}

#[tokio::test]
async fn public_holidays_do_not_use_up_holiday() {
    let t = Setup::new().await;
    let year = Date::today(&t.s.app.config).parts().0;
    let monday = Date::parse(&format!("{year}-06-01")).unwrap();
    let monday = monday.plus_days((7 - monday.weekday() as u32) % 7);
    t.add(1, "holiday", &monday.iso(), &monday.plus_days(4).iso()).await;
    assert_eq!(t.left().await, 40);
    t.post(&t.admin, "/api/staff/days-off", json!({ "date": monday.iso(), "name": "Summer day" })).await;
    assert_eq!(t.left().await, 42);
}

#[tokio::test]
async fn sick_days_do_not_use_up_holiday() {
    let t = Setup::new().await;
    let year = Date::today(&t.s.app.config).parts().0;
    assert_eq!(t.add(1, "sick", &format!("{year}-06-01"), &format!("{year}-06-10")).await.0, 200);
    assert_eq!(t.left().await, 50);
}

#[tokio::test]
async fn leave_over_new_year_counts_in_both_years() {
    let t = Setup::new().await;
    t.add(1, "holiday", "2024-12-30", "2025-01-03").await;
    let book = t.s.app.db.read(super::Book::read).unwrap();
    let eve = book.person(1).unwrap();
    assert_eq!((book.balance(eve, 2024).approved, book.balance(eve, 2025).approved), (4, 6));
}

#[tokio::test]
async fn half_a_day_counts_half() {
    let t = Setup::new().await;
    let day = t.monday().iso();
    let half = json!({ "kind": "holiday", "from": day, "to": day, "half": true });
    t.post(&t.admin, "/api/staff/1/leave", half.clone()).await;
    let page = t.s.page(&t.admin, "/staff/1").await.1;
    assert!(page.contains(">0.5 days<"));
}

#[tokio::test]
async fn two_halves_fit_in_a_day_but_not_three() {
    let t = Setup::new().await;
    let half = json!({ "kind": "holiday", "from": t.monday().iso(), "to": t.monday().iso(), "half": true });
    let mut answers = vec![];
    for _ in 0..3 {
        answers.push(t.post(&t.admin, "/api/staff/1/leave", half.clone()).await.0);
    }
    assert_eq!(answers, [200, 200, 422]);
}

#[tokio::test]
async fn leave_cannot_overlap() {
    let t = Setup::new().await;
    let monday = t.monday();
    t.ask(&t.eve, &monday.iso(), &monday.plus_days(2).iso()).await;
    assert_eq!(t.ask(&t.eve, &monday.plus_days(2).iso(), &monday.plus_days(3).iso()).await.0, 422);
}

#[tokio::test]
async fn people_cannot_ask_for_more_than_they_have() {
    let t = Setup::new().await;
    let monday = t.monday();
    let (status, answer) = t.ask(&t.eve, &monday.iso(), &monday.plus_days(5 * 7).iso()).await;
    assert!(status == 422 && answer["error"].as_str().unwrap().contains("you have 25 left"), "{answer}");
}

#[tokio::test]
async fn corrections_change_the_days_left() {
    let t = Setup::new().await;
    let year = Date::today(&t.s.app.config).parts().0;
    t.post(&t.admin, "/api/staff/1/corrections", json!({ "year": year, "halves": 5, "reason": "Carried over" })).await;
    assert_eq!(t.left().await, 55);
}

#[tokio::test]
async fn people_cannot_approve_their_own_leave() {
    let t = Setup::new().await;
    t.ask(&t.eve, &t.monday().iso(), &t.monday().iso()).await;
    assert_eq!(t.decide(&t.eve, 1, "approve").await, 403);
}

#[tokio::test]
async fn editors_cannot_add_approved_leave_for_themselves() {
    let t = Setup::new().await;
    let tom = t.tom("editor").await;
    let day = t.monday().iso();
    let leave = t.post(&tom, "/api/staff/2/leave", json!({ "kind": "holiday", "from": day, "to": day })).await.1;
    assert_eq!(leave["status"], "waiting");
}

#[tokio::test]
async fn a_leader_decides_for_the_team() {
    let t = Setup::new().await;
    let tom = t.tom("viewer").await;
    t.ask(&t.eve, &t.monday().iso(), &t.monday().iso()).await;
    assert!(t.s.page(&tom, "/my-time").await.1.contains("Requests from your team"));
    assert_eq!(t.decide(&tom, 1, "approve").await, 200);
}

#[tokio::test]
async fn others_cannot_decide() {
    let t = Setup::new().await;
    let tom = t.tom("viewer").await;
    t.person("Mia", json!({})).await;
    t.add(3, "holiday", &t.monday().iso(), &t.monday().iso()).await;
    assert_eq!(t.decide(&tom, 1, "cancel").await, 403);
}

#[tokio::test]
async fn declined_leave_gives_the_days_back() {
    let t = Setup::new().await;
    let today = Date::today(&t.s.app.config);
    // Seven days always contain five working days, but they may cross into the next year.
    t.ask(&t.eve, &today.iso(), &today.plus_days(6).iso()).await;
    assert_eq!(t.decide(&t.admin, 1, "decline").await, 200);
    assert_eq!(t.left().await, 50);
}

#[tokio::test]
async fn people_cannot_cancel_leave_that_began() {
    let t = Setup::new().await;
    let today = Date::today(&t.s.app.config);
    t.add(1, "holiday", &today.minus_days(7).iso(), &today.iso()).await;
    assert_eq!(t.decide(&t.eve, 1, "cancel").await, 409);
}

#[tokio::test]
async fn viewers_see_only_their_own_time() {
    let t = Setup::new().await;
    for path in ["/staff", "/staff/1", "/staff/new", "/staff/calendar", "/staff/hours", "/staff/hours.csv", "/staff/leave.csv?year=2026", "/staff/days-off",
        "/staff/1/hours", "/staff/1/edit", "/staff/1/delete", "/api/staff", "/api/staff/1", "/api/staff/1/shifts"] {
        assert_eq!(t.s.page(&t.eve, path).await.0, 403, "{path}");
    }
}

#[tokio::test]
async fn people_do_not_see_the_notes_about_them() {
    let t = Setup::new().await;
    t.s.call(&t.admin, Method::PUT, "/api/staff/1", Setup::details("Eve", json!({ "user": 2, "notes": "Wants to lead" }))).await;
    assert_eq!(t.s.call(&t.eve, Method::GET, "/api/my-time", Value::Null).await.1["person"]["notes"], "");
}

#[tokio::test]
async fn an_account_belongs_to_one_person() {
    let t = Setup::new().await;
    assert_eq!(t.person("Mia", json!({ "user": 2 })).await, 422);
}

#[tokio::test]
async fn someone_who_left_has_no_time_page() {
    let t = Setup::new().await;
    t.s.call(&t.admin, Method::PUT, "/api/staff/1", Setup::details("Eve", json!({ "user": 2, "ended": "2024-05-31" }))).await;
    assert_eq!(t.s.call(&t.eve, Method::GET, "/api/my-time", Value::Null).await.0, 404);
}

#[tokio::test]
async fn clocking_in_twice_is_refused() {
    let t = Setup::new().await;
    assert_eq!(t.post(&t.eve, "/api/my-time/clock-in", json!({})).await.0, 200);
    assert_eq!(t.post(&t.eve, "/api/my-time/clock-in", json!({})).await.0, 409);
}

#[tokio::test]
async fn clocking_out_ends_the_shift() {
    let t = Setup::new().await;
    t.post(&t.eve, "/api/my-time/clock-in", json!({})).await;
    t.post(&t.eve, "/api/my-time/clock-out", json!({})).await;
    assert_eq!(t.post(&t.eve, "/api/my-time/clock-out", json!({})).await.0, 409);
}

#[tokio::test]
async fn a_forgotten_shift_does_not_block_the_next_day() {
    let t = Setup::new().await;
    let shift = Shift { start: now_ms() - 20 * 3_600_000, end: None, pause: 0, note: String::new(), changed_by: String::new() };
    t.s.app.db.write(|w| hours::store(w, 1, &shift)).unwrap();
    assert_eq!(t.post(&t.eve, "/api/my-time/clock-in", json!({})).await.0, 200);
    assert!(t.s.page(&t.admin, "/staff/hours").await.1.contains("1 without an end") || Date::today(&t.s.app.config).parts().2 == 1);
}

#[tokio::test]
async fn breaks_are_taken_off() {
    let t = Setup::new().await;
    let shift: Shift = serde_json::from_value(t.work("08:00", "16:30", 45).await.1).unwrap();
    assert_eq!(shift.minutes(), 7 * 60 + 45);
}

#[tokio::test]
async fn a_night_shift_ends_the_next_day() {
    let t = Setup::new().await;
    let shift: Shift = serde_json::from_value(t.work("22:00", "06:00", 0).await.1).unwrap();
    assert_eq!(shift.minutes(), 8 * 60);
}

#[tokio::test]
async fn hours_cannot_overlap() {
    let t = Setup::new().await;
    t.work("08:00", "12:00", 0).await;
    assert_eq!(t.work("11:59", "13:00", 0).await.0, 422);
    assert_eq!(t.work("12:00", "13:00", 0).await.0, 200);
}

#[tokio::test]
async fn editing_hours_replaces_them() {
    let t = Setup::new().await;
    let start = t.work("08:00", "12:00", 0).await.1["start"].as_u64().unwrap();
    let new = t.shift("08:30", "12:00", 0);
    let shift = hours::save(&t.s.app, &t.user(), 1, Some(start), &new).unwrap();
    let all = t.s.app.db.read(|r| hours::shifts(r, 1, 0, u64::MAX)).unwrap();
    assert_eq!(all, [shift]);
}

#[tokio::test]
async fn deleting_a_person_deletes_their_records() {
    let t = Setup::new().await;
    t.work("08:00", "12:00", 0).await;
    t.add(1, "sick", "2025-06-02", "2025-06-03").await;
    t.s.call(&t.admin, Method::DELETE, "/api/staff/1", Value::Null).await;
    let left = t.s.app.db.read(|r| Ok((hours::shifts(r, 1, 0, u64::MAX)?.len(), r.list::<super::Leave>(super::LEAVES)?.len()))).unwrap();
    assert_eq!(left, (0, 0));
}

#[tokio::test]
async fn a_wrong_form_keeps_what_was_typed() {
    let t = Setup::new().await;
    let (status, page) = t.form("/staff/new", "name=Mia&job=Baker&started=2025-01-01&holiday=lots&Mon=on").await;
    assert!(status == 422 && page.contains("value=\"Baker\""));
}

#[tokio::test]
async fn the_form_saves_a_part_time_week() {
    let t = Setup::new().await;
    t.form("/staff/new", "name=Mia&started=2025-01-01&holiday=12.5&Mon=on&Sat=on").await;
    let mia = t.s.call(&t.admin, Method::GET, "/api/staff/3", Value::Null).await.1["person"].clone();
    assert_eq!((mia["holiday_halves"].as_i64(), &mia["works"]), (Some(25), &json!([true, false, false, false, false, true, false])));
}

#[tokio::test]
async fn every_page_opens() {
    let t = Setup::new().await;
    let start = t.work("08:00", "12:00", 0).await.1["start"].as_u64().unwrap();
    t.ask(&t.eve, &t.monday().iso(), &t.monday().iso()).await;
    t.post(&t.admin, "/api/staff/days-off", json!({ "date": "2026-01-01", "name": "New Year" })).await;
    for path in ["/staff", "/staff?show=former", "/staff/new", "/staff/1", "/staff/1/edit", "/staff/1/delete", "/staff/calendar", "/staff/calendar?month=2027-02",
        "/staff/hours", "/staff/hours?month=wrong", "/staff/hours.csv", "/staff/leave.csv?year=2027", "/staff/days-off", "/staff/1/hours", &format!("/staff/1/hours/{start}"), "/my-time"] {
        assert_eq!(t.s.page(&t.admin, path).await.0, 200, "{path}");
    }
    assert_eq!(t.s.page(&t.eve, "/my-time").await.0, 200);
}

impl Setup {
    fn user(&self) -> crate::auth::User {
        self.s.app.db.read(|r| Ok(r.get("users", 1)?.unwrap())).unwrap()
    }

    async fn form(&self, path: &str, form: &str) -> (u16, String) {
        let request = self.s.request(&self.admin, Method::POST, path).header("content-type", "application/x-www-form-urlencoded");
        let answer = request.body(form.to_owned()).send().await.unwrap();
        (answer.status().as_u16(), answer.text().await.unwrap())
    }
}
