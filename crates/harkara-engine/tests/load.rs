use echo_server::start;
use harkara_engine::{
    load::{run_load, users_at, LoadOptions, Profile},
    Session,
};
use harkara_model::Collection;
use serde_json::json;
use std::time::Duration;

#[test]
fn profiles_shape_the_number_of_users() {
    let at = |p, t| users_at(p, 100, t);
    assert_eq!(
        [at(Profile::Fixed, 0.0), at(Profile::Fixed, 0.99)],
        [100, 100]
    );
    assert_eq!(
        [
            at(Profile::RampUp, 0.0),
            at(Profile::RampUp, 0.25),
            at(Profile::RampUp, 0.5),
            at(Profile::RampUp, 0.9)
        ],
        [1, 50, 100, 100]
    );
    assert_eq!(
        [
            at(Profile::Spike, 0.1),
            at(Profile::Spike, 0.5),
            at(Profile::Spike, 0.9)
        ],
        [10, 100, 10]
    );
    assert_eq!(
        [
            at(Profile::Peak, 0.1),
            at(Profile::Peak, 0.5),
            at(Profile::Peak, 0.95)
        ],
        [20, 100, 20]
    );
    assert_eq!(users_at(Profile::Spike, 1, 0.1), 1);
}

#[tokio::test]
async fn a_load_test_measures_every_request() {
    let (h, log) = start().await;
    let c = json!({"info": {"name": "c"}, "item": [{"name": "ok", "request": format!("http://{h}/delay/5")}, {"name": "bad", "request": format!("http://{h}/status/500")}]});
    let options = LoadOptions {
        users: 4,
        duration: Duration::from_millis(600),
        profile: Profile::Fixed,
        ..Default::default()
    };
    let r = run_load(
        &Collection::from_value(c).unwrap(),
        &options,
        Session::default,
    )
    .await
    .unwrap();
    let total = log.lock().unwrap().len() as u64;
    // Requests that the end of the test cut off are not counted.
    assert!(
        r.total.requests <= total && r.total.requests + 4 >= total && r.total.requests > 40,
        "{} {total}",
        r.total.requests
    );
    let ok = &r.items[0];
    assert_eq!((ok.name.as_str(), ok.errors), ("ok", 0));
    assert!(ok.percentile(50.0) >= 5.0 && ok.percentile(50.0) <= ok.percentile(99.0));
    assert_eq!(r.items[1].errors, r.items[1].requests);
    assert!(r.per_second() > 50.0);
}
