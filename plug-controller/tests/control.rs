//! Button, attribute, LED and watchdog behaviour of the control service.

mod common;

use common::*;
use zigbee_plug_controller::NetworkStatus;
use zigbee_plug_core::{Fault, METER_SILENCE_MS};

fn plug() -> Plug {
    let mut plug = Remains::new_plug().start();
    plug.run(3_000);
    plug
}

fn exchange(plug: &mut Plug) -> Option<bool> {
    plug.service.exchange_relay(plug.now_ms, None)
}

#[test]
fn a_short_press_toggles_without_any_network() {
    let mut plug = plug();
    plug.service.set_network_status(NetworkStatus::Searching);
    plug.main_loop = false;
    plug.press(100);
    assert!(plug.relay_on());
    assert!(!plug.service.take_reset_request());
    plug.run(30_000);
    assert!(plug.relay_on(), "a long scan leaves the load on");
    assert_eq!(exchange(&mut plug), Some(true));
    plug.press(100);
    assert!(!plug.relay_on());
    // A local change wins over a command that crossed it.
    assert_eq!(plug.command(true), Some(false));
    assert_eq!(exchange(&mut plug), None);
}

#[test]
fn the_attribute_follows_a_trip_and_a_remote_on_does_not_get_through() {
    let mut plug = Plug::on_for(1_000);
    plug.main_loop = false;
    plug.meter = Meter::Reads(OVERLOAD);
    plug.run(7_000);
    assert_eq!(plug.service.guard().fault(), Some(Fault::OverCurrent));
    assert_eq!(exchange(&mut plug), Some(false));
    assert_eq!(exchange(&mut plug), None);
    assert_eq!(plug.command(true), Some(false));
}

#[test]
fn a_dropped_or_refused_on_becomes_off_in_the_attribute() {
    let mut plug = Plug::start(&Remains::new_plug(), Meter::Silent);
    plug.main_loop = false;
    assert_eq!(plug.command(true), None, "waits for the meter");
    plug.run(10_000);
    assert_eq!(exchange(&mut plug), Some(false));

    plug.meter = Meter::Reads(OVERLOAD);
    plug.run(1_000);
    assert_eq!(plug.command(true), Some(false));
}

#[test]
fn only_a_short_press_acknowledges_a_fault() {
    let mut plug = Plug::on_for(1_000);
    plug.meter = Meter::Reads(OVERLOAD);
    plug.run(7_000);
    plug.meter = Meter::Reads(GOOD);
    plug.run(5_000);
    assert!(plug.outputs.led_on, "the fault is shown");

    plug.press(4_100);
    assert!(plug.service.take_reset_request());
    plug.service.finish_reset();
    assert_eq!(
        plug.service.guard().fault(),
        Some(Fault::OverCurrent),
        "a factory reset does not clear it"
    );

    plug.press(100);
    assert_eq!(plug.service.guard().fault(), None);
    assert!(!plug.relay_on(), "acknowledging does not switch on");
    plug.run(4_000);
    plug.press(100);
    assert!(plug.relay_on());
}

#[test]
fn a_long_press_opens_the_relay_and_holds_it_until_the_reset_is_done() {
    let mut plug = Plug::on_for(1_000);
    plug.press(4_100);
    assert!(!plug.relay_on());
    assert!(plug.service.take_reset_request());
    assert!(!plug.service.take_reset_request());
    plug.press(100);
    for _ in 0..2 {
        assert_eq!(plug.command(true), Some(false));
        assert!(!plug.service.guard().wants_on());
    }

    plug.service.finish_reset();
    assert_eq!(plug.command(true), None);
    plug.run(10);
    assert!(plug.relay_on());
}

#[test]
fn an_off_ends_the_time_limit_of_the_on_before() {
    let mut plug = Plug::on_for(1_000);
    plug.main_loop = false;
    plug.service.limit_on_time(plug.now_ms, Some(5_000));
    plug.press(100);
    plug.press(100);
    assert!(plug.relay_on());
    plug.run(20_000);
    assert!(plug.relay_on());
}

#[test]
fn a_dead_meter_is_shown_even_with_the_relay_open() {
    let mut plug = Plug::start(&Remains::new_plug(), Meter::Silent);
    plug.run(1_000);
    assert!(!plug.outputs.led_on);
    plug.run(METER_SILENCE_MS);
    assert!(plug.outputs.led_on);
    assert!(plug.outputs.feed_watchdog, "restarting does not help");
}
