//! Relations in the generated Rust client of ../../go/relations/relations.udb, against a
//! real PostgreSQL named by UDB_PG_URL: a self relation with a nullable key, and a relation
//! over a key of two columns. One query fills a relation on every record.
use relations::runtime::{self as rt, Cond, Query};
use relations::*;

#[tokio::test(flavor = "multi_thread")]
async fn relations_load_in_one_query_and_conditions_reach_across_them() -> rt::Result<()> {
    let Some(url) = testkit::scratch("UDB_PG_URL", "relations").await else {
        return Ok(());
    };
    let schema = testkit::repo("clients/go/relations/relations.udb");
    testkit::run_udb(&["push", &schema, "--url", &url], &[]);
    let db = Db::new(rt::pool(&url, 4)?);

    let person = |id: i64, name: &str, manager: Option<i64>| PersonCreate {
        manager_id: manager,
        ..PersonCreate::new(id, name)
    };
    db.person()
        .create_many(vec![
            person(1, "Ada", None),
            person(2, "Bo", Some(1)),
            person(3, "Cy", Some(1)),
            person(4, "Di", Some(2)),
        ])
        .await?;
    db.room()
        .create(RoomCreate::new("north", 1_i64, "Atrium"))
        .await?;
    db.room()
        .create(RoomCreate::new("north", 11_i64, "Annex"))
        .await?;
    let seat = |id: i64, number: i64, person: Option<i64>| SeatCreate {
        person_id: person,
        ..SeatCreate::new(id, "north", number)
    };
    db.seat()
        .create_many(vec![
            seat(1, 1, Some(2)),
            seat(2, 1, None),
            seat(3, 11, Some(2)),
        ])
        .await?;

    // A self relation: a NULL key relates to nothing, and both directions load.
    let mut people = db
        .person()
        .find_many(Query::new().order_by(person::ID.asc()))
        .await?;
    db.load_person_manager(&mut people).await?;
    db.load_person_reports(&mut people).await?;
    db.load_person_seats(&mut people).await?;
    let manager = |p: &Person| p.manager.as_ref().map(|m| m.name.clone());
    assert_eq!(manager(&people[0]), None);
    assert_eq!(manager(&people[1]).as_deref(), Some("Ada"));
    assert_eq!(manager(&people[3]).as_deref(), Some("Bo"));
    let reports: Vec<Vec<i64>> = people
        .iter()
        .map(|p| p.reports.iter().map(|r| r.id).collect())
        .collect();
    assert_eq!(reports, [vec![2, 3], vec![4], vec![], vec![]]);
    assert_eq!(
        people[1].seats.iter().map(|s| s.id).collect::<Vec<_>>(),
        [1, 3]
    );

    // A key of two columns: each seat gets its own room, each room its seats, in key order.
    let mut seats = db
        .seat()
        .find_many(Query::new().order_by(seat::ID.asc()))
        .await?;
    db.load_seat_room(&mut seats).await?;
    db.load_seat_person(&mut seats).await?;
    let rooms: Vec<_> = seats
        .iter()
        .map(|s| s.room.as_ref().map(|r| r.name.as_str()))
        .collect();
    assert_eq!(rooms, [Some("Atrium"), Some("Atrium"), Some("Annex")]);
    assert_eq!(seats[1].person, None);
    assert_eq!(
        seats[0].person.as_ref().map(|p| p.name.as_str()),
        Some("Bo")
    );
    let mut rooms = db
        .room()
        .find_many(Query::new().order_by(room::NUMBER.asc()))
        .await?;
    db.load_room_seats(&mut rooms).await?;
    assert_eq!(
        rooms[0].seats.iter().map(|s| s.id).collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(
        db.room()
            .find_one(&("north".to_string(), 11))
            .await?
            .map(|r| r.name),
        Some("Annex".into())
    );

    // Conditions over related records, and their negation.
    let seated = db
        .person()
        .find_many(where_person_seats(Cond::default()))
        .await?;
    assert_eq!(seated.iter().map(|p| p.id).collect::<Vec<_>>(), [2]);
    assert_eq!(
        db.person()
            .count(where_person_seats(Cond::default()).not())
            .await?,
        3
    );
    let managed_by_ada = db
        .person()
        .find_many(
            Query::new()
                .filter(where_person_manager(person::NAME.eq("Ada")))
                .order_by(person::ID.asc()),
        )
        .await?;
    assert_eq!(
        managed_by_ada.iter().map(|p| p.id).collect::<Vec<_>>(),
        [2, 3]
    );
    assert_eq!(
        db.seat()
            .count(where_seat_room(room::NAME.eq("Annex")))
            .await?,
        1
    );

    // Loading nothing asks nothing and fails nothing.
    db.load_person_seats(&mut []).await?;
    Ok(())
}
