//! The table in `docs/safety.md`, row by row.
//!
//! Every row there has exactly one case here with the same text, in the same
//! order. The case produces the situation and reports what the relay did.

mod common;

use common::*;
use zigbee_plug_controller::{HEALTHY_RUNNING_MS, StartUp};
use zigbee_plug_core::Fault;

const CLOSES: &str = "closes";
const OPENS_FAULT: &str = "opens, fault";
const OPEN: &str = "stays open";
const OPEN_FAULT: &str = "stays open, fault";

type Case = (&'static str, fn() -> &'static str);

/// Settled for longer than anything waits.
const LONG: u32 = 70_000;

fn after_start(remains: Remains) -> &'static str {
    match remains.relay_after_start() {
        (true, None) => CLOSES,
        (false, None) => OPEN,
        (false, Some(_)) => OPEN_FAULT,
        (true, Some(_)) => "closed with a fault",
    }
}

fn while_running(plug: &Plug) -> &'static str {
    match (plug.relay_on(), plug.service.guard().fault()) {
        (true, None) => CLOSES,
        (false, None) => OPEN,
        (false, Some(_)) => OPENS_FAULT,
        (true, Some(_)) => "closed with a fault",
    }
}

fn on_with(meter: Meter) -> &'static str {
    let mut plug = Plug::start(&Remains::new_plug(), meter);
    plug.run(3_000);
    let _ = plug.command(true);
    plug.run(20_000);
    plug.meter = Meter::Reads(GOOD);
    plug.run(5_000);
    while_running(&plug)
}

fn running_with(meter: Meter) -> &'static str {
    let mut plug = Plug::on_for(LONG);
    plug.main_loop = false;
    plug.meter = meter;
    plug.run(12_000);
    while_running(&plug)
}

/// Settled on, then `event`, and the power fails.
fn power_fails_after(event: impl FnOnce(&mut Plug)) -> &'static str {
    let mut plug = Plug::on_for(LONG);
    event(&mut plug);
    after_start(plug.power_cut())
}

/// The setting was made long ago, and the plug was last switched to `on`.
fn power_fails_with(start_up: StartUp, on: bool) -> &'static str {
    let mut plug = Plug::on_for(LONG);
    plug.set_start_up(start_up);
    if !on {
        let _ = plug.command(false);
    }
    plug.run(LONG);
    after_start(plug.power_cut())
}

/// Settled on, then the main loop hangs, `event` happens, and the watchdog
/// resets the chip.
fn hangs_with(event: impl FnOnce(&mut Plug)) -> &'static str {
    let mut plug = Plug::on_for(LONG);
    plug.main_loop = false;
    event(&mut plug);
    after_start(plug.hang())
}

fn hangs_with_setting(start_up: StartUp, on: bool) -> &'static str {
    let mut plug = Plug::on_for(LONG);
    plug.set_start_up(start_up);
    if !on {
        let _ = plug.command(false);
    }
    plug.run(LONG);
    after_start(plug.hang())
}

const CASES: &[Case] = &[
    // Running
    ("On, and three good readings in a row", || {
        let mut plug = Remains::new_plug().start();
        let _ = plug.command(true);
        plug.run(3_000);
        while_running(&plug)
    }),
    ("On, but the meter stays silent for 10 s", || {
        on_with(Meter::Silent)
    }),
    ("On while a limit is exceeded", || {
        on_with(Meter::Reads(OVERLOAD))
    }),
    ("Current or power above its limit for 5 s", || {
        running_with(Meter::Reads(OVERLOAD))
    }),
    ("Voltage above its limit for 5 s", || {
        running_with(Meter::Reads(SURGE))
    }),
    ("Voltage below its limit for 5 s", || {
        running_with(Meter::Reads(SAG))
    }),
    ("Meter silent for 10 s", || running_with(Meter::Silent)),
    ("Meter contradicts itself three times in a row", || {
        running_with(Meter::Contradicts)
    }),
    ("On after a fault, before the button was pressed", || {
        let mut plug = Plug::on_for(LONG);
        plug.meter = Meter::Reads(OVERLOAD);
        plug.run(10_000);
        plug.meter = Meter::Reads(GOOD);
        plug.run(5_000);
        let _ = plug.command(true);
        plug.run(5_000);
        match while_running(&plug) {
            OPENS_FAULT => OPEN_FAULT,
            other => other,
        }
    }),
    (
        "On for a limited time ends while the main loop hangs",
        || {
            let mut plug = Plug::on_for(LONG);
            plug.service.limit_on_time(plug.now_ms, Some(30_000));
            plug.main_loop = false;
            plug.run(29_990);
            assert!(plug.relay_on());
            plug.run(10);
            if plug.relay_on() { CLOSES } else { "opens" }
        },
    ),
    // Power returns
    ("Power returns: was closed for 10 s or longer", || {
        power_fails_after(|_| {})
    }),
    ("Power returns: the supply sagged before it failed", || {
        power_fails_after(|plug| {
            plug.meter = Meter::Reads(SAG);
            plug.run(2_000);
        })
    }),
    (
        "Power returns: failed again before or just after the relay closed",
        || {
            let mut remains = Plug::on_for(LONG).power_cut();
            for life_ms in [500, 2_900, 3_500, 6_000] {
                let mut plug = remains.start();
                plug.run(life_ms);
                remains = plug.power_cut();
            }
            after_start(remains)
        },
    ),
    ("Power returns: was off", || {
        power_fails_with(StartUp::Previous, false)
    }),
    (
        "Power returns: switched off by button while the main loop hung",
        || {
            power_fails_after(|plug| {
                plug.main_loop = false;
                plug.press(100);
            })
        },
    ),
    (
        "Power returns: an On was accepted, but the relay never closed",
        || {
            let mut plug = Plug::start(&Remains::new_plug(), Meter::Silent);
            let _ = plug.command(true);
            plug.run(5_000);
            assert!(plug.service.guard().wants_on());
            after_start(plug.power_cut())
        },
    ),
    ("Power returns: was closed for less than 10 s", || {
        after_start(Plug::on_for(9_000).power_cut())
    }),
    ("Power returns: was on for a limited time", || {
        power_fails_after(|plug| {
            plug.service.limit_on_time(plug.now_ms, Some(3_600_000));
            plug.run(LONG);
        })
    }),
    (
        "Power returns: failed during an overload, before the trip",
        || {
            power_fails_after(|plug| {
                plug.main_loop = false;
                plug.meter = Meter::Reads(OVERLOAD);
                plug.run(1_000);
                assert!(plug.relay_on());
            })
        },
    ),
    (
        "Power returns: the same while the overload pulled the voltage down",
        || {
            power_fails_after(|plug| {
                plug.main_loop = false;
                plug.meter = Meter::Reads(SAG_AND_OVERLOAD);
                plug.run(1_000);
            })
        },
    ),
    ("Power returns: failed right after any trip", || {
        for meter in [
            Meter::Reads(OVERLOAD),
            Meter::Reads(SURGE),
            Meter::Reads(SAG),
            Meter::Silent,
            Meter::Contradicts,
        ] {
            let result = power_fails_after(|plug| {
                plug.main_loop = false;
                plug.meter = meter;
                while plug.relay_on() {
                    plug.run(10);
                }
            });
            assert_eq!(result, OPEN_FAULT);
        }
        OPEN_FAULT
    }),
    ("Power returns: the stored state is lost", || {
        let mut remains = Plug::on_for(LONG).power_cut();
        remains.flash.bytes.fill(0x55);
        after_start(remains)
    }),
    ("Power returns, setting off", || {
        power_fails_with(StartUp::Off, true)
    }),
    ("Power returns, setting on: was off", || {
        power_fails_with(StartUp::On, false)
    }),
    ("Power returns, setting toggle: was off", || {
        power_fails_with(StartUp::Toggle, false)
    }),
    ("Power returns, setting toggle: was on", || {
        power_fails_with(StartUp::Toggle, true)
    }),
    ("Power returns, setting on: a fault is latched", || {
        power_fails_after(|plug| {
            plug.set_start_up(StartUp::On);
            plug.run(LONG);
            plug.meter = Meter::Reads(OVERLOAD);
            plug.run(10_000);
        })
    }),
    // Watchdog reset
    ("Watchdog reset: was closed and nothing was wrong", || {
        hangs_with(|_| {})
    }),
    (
        "Watchdog reset: any limit was exceeded, also under-voltage",
        || {
            for reading in [SAG, SAG_AND_OVERLOAD, OVERLOAD] {
                let mut plug = Plug::on_for(LONG);
                plug.meter = Meter::Reads(reading);
                plug.run(1_000);
                assert!(plug.relay_on());
                assert!(!plug.reset().relay_after_start().0);
            }
            let mut plug = Plug::on_for(LONG);
            plug.meter = Meter::Reads(SAG);
            plug.run(1_000);
            after_start(plug.reset())
        },
    ),
    ("Watchdog reset: switched off by button since", || {
        hangs_with(|plug| plug.press(100))
    }),
    (
        "Watchdog reset: a long press asked for a factory reset",
        || hangs_with(|plug| plug.press(4_100)),
    ),
    ("Watchdog reset: was on for a limited time", || {
        hangs_with(|plug| plug.service.limit_on_time(plug.now_ms, Some(3_600_000)))
    }),
    (
        "Watchdog reset: the retained mark is missing or damaged",
        || {
            for mark in [[0; 2], [0xFF; 2], [0xA6, 0xC3], [0x3C, 0x59]] {
                let remains = Remains {
                    mark,
                    ..Plug::on_for(LONG).hang()
                };
                assert_eq!(after_start(remains), OPEN);
            }
            OPEN
        },
    ),
    ("Reset that the watchdog flag does not confirm", || {
        after_start(Remains {
            watchdog: false,
            ..Plug::on_for(LONG).hang()
        })
    }),
    ("Watchdog reset, setting on: was off", || {
        hangs_with_setting(StartUp::On, false)
    }),
    (
        "Watchdog reset, setting on: was closed and nothing was wrong",
        || hangs_with_setting(StartUp::On, true),
    ),
    ("Watchdog reset, setting toggle", || {
        assert_eq!(hangs_with_setting(StartUp::Toggle, false), OPEN);
        hangs_with_setting(StartUp::Toggle, true)
    }),
    ("Watchdog reset, setting off", || {
        hangs_with_setting(StartUp::Off, true)
    }),
    (
        "Third watchdog reset without an hour of healthy running between",
        || {
            let mut plug = Plug::on_for(LONG);
            for _ in 0..2 {
                let remains = plug.hang();
                plug = remains.start();
                plug.run(HEALTHY_RUNNING_MS / 2);
                assert!(plug.relay_on());
            }
            after_start(plug.hang())
        },
    ),
];

#[test]
fn the_relay_does_what_the_table_says() {
    let document = include_str!("../../docs/safety.md");
    let table: Vec<(&str, &str)> = document
        .lines()
        .skip_while(|line| !line.starts_with("| Situation | Relay |"))
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .map(|line| {
            let mut cells = line.trim_matches('|').split('|').map(str::trim);
            (cells.next().unwrap(), cells.next().unwrap())
        })
        .collect();
    let cases: Vec<(&str, &str)> = CASES
        .iter()
        .map(|&(situation, relay)| (situation, relay()))
        .collect();
    for (index, case) in cases.iter().enumerate() {
        assert_eq!(table.get(index), Some(case), "row {}", index + 1);
    }
    assert_eq!(table.len(), cases.len());
}

#[test]
fn only_healthy_running_forgives_watchdog_resets() {
    let resets = |plug: &Plug| plug.service.stored().watchdog_resets;
    let after_reset = || {
        let plug = Plug::on_for(LONG).hang().start();
        assert_eq!(resets(&plug), 1);
        plug
    };

    let mut plug = after_reset();
    plug.run(HEALTHY_RUNNING_MS);
    assert_eq!(resets(&plug), 1);
    plug.run(5_000);
    assert_eq!(resets(&plug), 0);

    // An hour without a meter, or with a limit exceeded now and then.
    let mut plug = after_reset();
    let _ = plug.command(false);
    plug.meter = Meter::Silent;
    plug.run(2 * HEALTHY_RUNNING_MS);
    assert_eq!(resets(&plug), 1);
    for _ in 0..4 {
        plug.meter = Meter::Reads(GOOD);
        plug.run(HEALTHY_RUNNING_MS / 2);
        plug.meter = Meter::Reads(SAG);
        plug.run(1_000);
    }
    assert_eq!(resets(&plug), 1);

    // Acknowledging another fault does not forgive them either.
    let mut plug = after_reset();
    plug.run(5_000);
    plug.meter = Meter::Contradicts;
    plug.run(5_000);
    assert_eq!(plug.service.guard().fault(), Some(Fault::MeterImplausible));
    plug.meter = Meter::Reads(GOOD);
    plug.press(100);
    plug.run(LONG);
    assert_eq!(plug.service.guard().fault(), None);
    assert_eq!(resets(&plug), 1);
}

#[test]
fn acknowledging_repeated_resets_starts_the_count_again() {
    let mut plug = Plug::on_for(LONG);
    for _ in 0..3 {
        plug = plug.hang().start();
        plug.run(5_000);
    }
    assert_eq!(plug.service.guard().fault(), Some(Fault::RepeatedResets));
    plug.press(100);
    plug.run(LONG);
    assert_eq!(plug.service.stored().watchdog_resets, 0);
    assert_eq!(plug.service.stored().fault, None);
}

/// The one accepted gap: power fails in the same interrupt as a trip that had
/// no warning, before the first bit is programmed. Every later position of the
/// cut, also in the store that follows and in a change of sectors, inhibits.
#[test]
fn only_a_cut_before_the_first_bit_of_a_trip_allows_a_reclosing() {
    for meter in [
        Meter::Reads(OVERLOAD),
        Meter::Reads(SURGE),
        Meter::Reads(SAG),
        Meter::Silent,
        Meter::Contradicts,
    ] {
        // Different fill levels of the sector.
        for stores in [0, 122, 123, 124, 125, 126, 127] {
            let mut before = Plug::on_for(LONG);
            for _ in 0..stores {
                let state = before.main_state;
                before.service.store(before.now_ms, state, true).unwrap();
            }
            let start = before.power_cut();
            for steps in 0.. {
                let mut plug = start.start();
                plug.run(14_000);
                plug.main_loop = false;
                plug.flash.cut_after(steps);
                plug.meter = meter;
                plug.run(12_000);
                assert!(!plug.relay_on());
                plug.main_loop = true;
                plug.run(200);
                let (relay_on, fault) = plug.power_cut().relay_after_start();
                assert_eq!(relay_on, steps == 0);
                assert_eq!(fault.is_some(), steps != 0);
                if plug.flash.0.borrow().steps_left != 0 {
                    break;
                }
            }
        }
    }
}

/// If the cut did hit that interrupt, the next trip is stored like any other.
#[test]
fn a_second_trip_is_durable() {
    let mut plug = Plug::on_for(LONG);
    plug.meter = Meter::Reads(OVERLOAD);
    let remains = plug.power_cut();
    let mut plug = remains.start();
    plug.run(3_000);
    assert!(plug.relay_on(), "the one reclosing");
    plug.main_loop = false;
    plug.meter = Meter::Reads(OVERLOAD);
    plug.run(1_000);
    let (relay_on, fault) = plug.power_cut().relay_after_start();
    assert_eq!(
        (relay_on, fault),
        (false, Some(Fault::InterruptedViolation))
    );
}

#[test]
fn a_flash_that_cannot_store_an_inhibit_opens_the_relay() {
    let mut plug = Plug::on_for(LONG);
    plug.main_loop = false;
    plug.meter = Meter::Reads(OVERLOAD);
    plug.flash.cut_after(0);
    plug.run(1_000);
    assert!(plug.relay_on());
    plug.run(510);
    assert!(!plug.relay_on());
    assert_eq!(plug.service.guard().fault(), Some(Fault::Storage));
}

#[test]
fn a_setting_survives_and_applies_from_the_next_start() {
    for start_up in [StartUp::Off, StartUp::On, StartUp::Toggle] {
        let mut plug = Plug::on_for(LONG);
        plug.set_start_up(start_up);
        plug.run(10_000);
        assert!(plug.relay_on(), "nothing changes now");
        let next = plug.power_cut().start();
        assert_eq!(next.service.stored().start_up, start_up);
    }
}

/// Toggling as fast as the button allows, for an hour.
#[test]
fn ordinary_changes_wear_the_flash_slowly() {
    let mut plug = Plug::on_for(LONG);
    let before = plug.flash.0.borrow().erases;
    for _ in 0..7_200 {
        plug.press(200);
        plug.run(200);
    }
    // One record in ten seconds fills a sector in 21 minutes.
    let erases = plug.flash.0.borrow().erases - before;
    assert!(erases <= 3, "{erases}");
}
