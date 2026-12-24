//! The Green Power Proxy Table on sectors that are erased ahead of time.

#[path = "../../../plug-controller/tests/common/mod.rs"]
mod common;
mod moments;

use common::{ByteFlash, Flash, Glitch, Nor, Plug, Remains};
use moments::{Door, Heater, SECTOR_B, load, state};
use plug_router_app::{Prepared, SpareSector};
use zigbee_gp::proxy::ProxyEntry;
use zigbee_gp::types::{GpdId, KeyType, SecurityLevel};
use zigbee_plug_controller::{FlashWork, Moments, Sectors};
use zigbee_runtime::gp_store::{
    GpProxyJournal, GpProxyStore, GpStoreError, PersistentGpProxyTable,
};
use zigbee_runtime::security_journal::SecurityStateJournal;
use zigbee_runtime::security_store::SecurityStateStore;

type GpSectors<M> = Sectors<ByteFlash, M>;
type GpStore<'a, M> = Prepared<GpProxyJournal<&'a GpSectors<M>>>;

fn sectors<M: Moments + Clone>(flash: &Flash, moments: &M) -> GpSectors<M> {
    Sectors::new(ByteFlash(flash.clone()), moments.clone())
}

fn open<M: Moments>(sectors: &GpSectors<M>) -> GpStore<'_, M> {
    let mut store = Prepared::new(GpProxyJournal::new(sectors, 0, SECTOR_B));
    store.locate();
    store
}

/// One switch, paired `pairing` times, after its frame `counter`. Another pairing
/// needs a record of 1 KiB and room for the counter behind it, two to a sector;
/// another counter 32 bytes.
fn table(pairing: u32, counter: u32) -> PersistentGpProxyTable {
    let mut switch = ProxyEntry::new(GpdId::SrcId(7));
    switch.derived_group = true;
    switch.security_level = SecurityLevel::FullCounterMic;
    switch.key_type = KeyType::IndividualKey;
    switch.key = Some([0x5A; 16]);
    switch.frame_counter = counter;
    let other = ProxyEntry::new(GpdId::SrcId(1_000 + pairing));
    let entries = [switch.with_counter_exact(true), other];
    PersistentGpProxyTable::capture([0x33; 8], &entries).unwrap()
}

/// What the next start reads, by the core's own journal.
fn found(flash: &Flash) -> Option<PersistentGpProxyTable> {
    let flash = ByteFlash(Flash::new(flash.content()));
    let mut journal = GpProxyJournal::<_>::new(flash, 0, SECTOR_B);
    let mut table = PersistentGpProxyTable::default();
    journal.load_into(&mut table).unwrap().then_some(table)
}

#[test]
fn no_store_of_a_running_plug_waits_for_an_erase() {
    let (flash, door) = (Flash::new(Nor::new()), Door::default());
    let sectors = sectors(&flash, &door);
    let mut store = open(&sectors);
    for round in 0..600 {
        store.store(&table(round / 50, round)).unwrap();
        assert_eq!(found(&flash), Some(table(round / 50, round)));
        sectors.prepare();
    }
    let erases = door.erases();
    assert!(erases.len() > 6, "{}", erases.len());
    // The very first one is at the start.
    assert!(
        erases[1..]
            .iter()
            .all(|work| *work == FlashWork::EraseAhead)
    );
}

/// The meter may be answering. So nothing goes to the flash without a question.
#[test]
fn every_page_and_every_erase_asks_first() {
    let (flash, door) = (Flash::new(Nor::new()), Door::default());
    let sectors = sectors(&flash, &door);
    let mut store = open(&sectors);
    for round in 0..200 {
        store.store(&table(round / 20, round)).unwrap();
        sectors.prepare();
    }
    let (writes, erases) = flash.writes();
    let pages = door.done.borrow().len() - door.erases().len();
    assert_eq!((pages, door.erases().len()), (writes, erases));
    assert!(pages > 400, "{pages}");
}

/// No good moment for a long time. The store waits for it: an empty table is
/// never called stored while the old pairings are what the next start finds.
#[test]
fn nothing_counts_as_stored_before_it_is() {
    let (flash, door) = (Flash::new(Nor::new()), Door::default());
    let sectors = sectors(&flash, &door);
    let mut store = open(&sectors);
    door.never_ahead.set(true);
    for pairing in 0..8 {
        store.store(&table(pairing, 1)).unwrap();
    }
    door.done.borrow_mut().clear();
    door.waits.set(1_000);
    let empty = PersistentGpProxyTable::empty([0x33; 8]);
    store.store(&empty).unwrap();
    assert_eq!(door.waits.get(), 0);
    assert_eq!(door.erases(), [FlashWork::EraseNow]);
    assert_eq!(found(&flash), Some(empty));
}

/// After a start the journal is only read. The sector it needs next is made
/// ready all the same, with the relay still open.
#[test]
fn a_restored_journal_has_its_spare_sector_at_once() {
    for stored in 0..=9 {
        let flash = Flash::new(Nor::new());
        {
            let sectors = sectors(&flash, &Door::default());
            let mut store = open(&sectors);
            for pairing in 0..stored {
                store.store(&table(pairing, 1)).unwrap();
            }
        }
        let door = Door::default();
        let sectors = sectors(&flash, &door);
        let mut store = open(&sectors);
        assert!(sectors.is_ready(), "{stored}");
        assert_eq!(door.erases().len(), 1);
        assert_eq!(
            found(&flash),
            stored.checked_sub(1).map(|pairing| table(pairing, 1))
        );
        // The relay closes. Another sector full of pairings needs no erase.
        door.never_ahead.set(true);
        for pairing in 100..102 {
            store.store(&table(pairing, 1)).unwrap();
        }
        assert_eq!(door.erases().len(), 1, "{stored}");
        assert_eq!(found(&flash), Some(table(101, 1)));
    }
}

/// A store that had to wait says nothing about the flash. An error is an error,
/// before and after.
#[test]
fn a_flash_error_is_reported_after_a_wait_too() {
    let (flash, door) = (Flash::new(Nor::new()), Door::default());
    let sectors = sectors(&flash, &door);
    let mut store = open(&sectors);
    door.never_ahead.set(true);
    for pairing in 0..9 {
        door.waits.set(3);
        store.store(&table(pairing, 1)).unwrap();
    }
    let mut loaded = PersistentGpProxyTable::default();
    flash.go_wrong(Glitch::Unreadable, 0, usize::MAX);
    assert_eq!(store.load_into(&mut loaded), Err(GpStoreError::Hardware));
    flash.recover();
    // Where the newest record is, nobody knows now. So nothing is erased.
    door.never_ahead.set(false);
    let erases = door.erases().len();
    sectors.prepare();
    assert_eq!(door.erases().len(), erases);

    flash.go_wrong(Glitch::Refused, 0, usize::MAX);
    assert_eq!(store.store(&table(50, 1)), Err(GpStoreError::Hardware));
    flash.recover();
    store.store(&table(51, 1)).unwrap();
    assert_eq!(found(&flash), Some(table(51, 1)));
    sectors.prepare();
    assert_eq!(found(&flash), Some(table(51, 1)));
}

/// A cut in every third step of erases, pairings and counters.
#[test]
fn a_power_cut_leaves_the_last_stored_table_or_the_next() {
    let mut cuts = 0;
    for steps in (0..).step_by(3) {
        let (flash, door) = (Flash::new(Nor::new()), Door::default());
        let sectors = sectors(&flash, &door);
        let mut store = open(&sectors);
        let content = |round: u32| table(round / 2, round);
        for round in 0..6 {
            store.store(&content(round)).unwrap();
        }
        flash.cut_after(steps);
        let mut stored = 5;
        for round in 6..20 {
            // The relay closes and opens in between.
            door.never_ahead.set(round % 8 < 3);
            sectors.prepare();
            if store.store(&content(round)).is_err() {
                break;
            }
            stored = round;
        }
        let found = found(&flash);
        // A pairing is written before its counter is marked as exact. Between
        // the two, the next start only skips some counters.
        let half = {
            let mut entries: Vec<_> = content(stored + 1).entries().flatten().collect();
            entries[0] = entries[0].clone().with_counter_exact(false);
            PersistentGpProxyTable::capture([0x33; 8], &entries).unwrap()
        };
        assert!(
            [content(stored), content(stored + 1), half]
                .map(Some)
                .contains(&found),
            "after {steps} steps: {stored}"
        );
        if stored == 19 {
            break;
        }
        cuts += 1;
    }
    assert!(cuts > 500, "{cuts}");
}

/// A heater that is never switched off, a switch pressed once a minute, which is
/// as often as single presses are stored, and a new pairing every four hours. The
/// frame counters of the network go on next to it. Returns the erases.
fn heat(gp: &Flash, current_ma: u32, days: u32) -> u32 {
    let mut plug = Remains::new_plug().start();
    plug.run(2_000);
    let heater = Heater::new(plug);
    let (gp_sectors, security_flash) = (sectors(gp, &heater), Flash::new(Nor::new()));
    let mut store = open(&gp_sectors);
    let security_sectors = Sectors::new(ByteFlash(security_flash.clone()), heater.clone());
    let mut security = Prepared::new(SecurityStateJournal::new(security_sectors, 0, SECTOR_B));
    security.locate();
    {
        let plug = &mut *heater.plug.borrow_mut();
        plug.meter = load(current_ma);
        let _ = plug.command(true);
        plug.run(1_000 - plug.now_ms % 1_000);
        plug.run(4_000);
        assert!(plug.relay_on());
    }
    heater.erases.set(0);
    for minute in 1..=days * 24 * 60 {
        // Half a second after a reading: an erase would have to wait.
        heater.plug.borrow_mut().run(500);
        let pressed = table(500 + minute / 240, minute);
        store.store(&pressed).unwrap();
        assert_eq!(found(gp), Some(pressed), "the frame may go on now");
        if minute % 15 == 0 {
            security.store(&state(minute)).unwrap();
        }
        for _ in 0..60 {
            let plug = &mut *heater.plug.borrow_mut();
            plug.main_state.energy_uwh += u64::from(current_ma) * 230 / 3_600;
            plug.main_pass();
            plug.now_ms += 990 - plug.now_ms % 1_000;
            Heater::interrupt(plug);
            assert!(plug.relay_on(), "{:?}", plug.service.guard().fault());
        }
        gp_sectors.prepare();
        security.prepare();
    }
    assert_eq!(heater.waits.get(), 0, "the main loop waited");
    heater.erases.get()
}

#[test]
fn a_constant_load_loses_no_counter_and_stops_nothing() {
    for current_ma in [4_000, 15_900] {
        let erases = heat(&Flash::new(Nor::new()), current_ma, 7);
        assert!(erases > 70, "{erases}");
    }
}

#[test]
fn no_store_waits_after_a_start_at_any_fill_level() {
    for stored in (0..=130).step_by(5) {
        let flash = Flash::new(Nor::new());
        {
            let sectors = sectors(&flash, &Door::default());
            let mut store = open(&sectors);
            for round in 0..stored {
                store.store(&table(round / 30, round)).unwrap();
            }
        }
        heat(&flash, 12_000, 1);
    }
}

/// Pairings faster than the sectors last, at full load and with the slowest
/// erase.
#[test]
fn a_burst_of_pairings_waits_for_the_next_reading_at_most() {
    let mut longest_ms = 0;
    for phase_ms in (0..1_000).step_by(50) {
        let mut plug = Plug::on_for(20_000);
        plug.meter = load(15_900);
        plug.run(1_000);
        let heater = Heater::new(plug);
        let flash = Flash::new(Nor::new());
        let sectors = sectors(&flash, &heater);
        let mut store = Prepared::new(GpProxyJournal::<_>::new(&sectors, 0, SECTOR_B));
        for pairing in 1..30 {
            heater.plug.borrow_mut().run(phase_ms % 70);
            longest_ms = longest_ms.max(heater.time(|| store.store(&table(pairing, 1)).unwrap()));
            assert_eq!(found(&flash), Some(table(pairing, 1)));
        }
        assert!(heater.plug.borrow().relay_on());
    }
    // As in docs/safety.md.
    assert!((1_600..=1_900).contains(&longest_ms), "{longest_ms}");
}
