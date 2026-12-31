//! Every storage write boundary, replayed on independent FaultStorage disks.

use std::{io, path::Path};

use super::{FaultStorage, Storage};

struct Step<'a> {
    name: &'static str,
    run: Box<dyn FnOnce(&FaultStorage) -> io::Result<()> + 'a>,
}

fn every_cut<E: std::fmt::Debug>(
    disk: &FaultStorage,
    steps: Vec<Step<'_>>,
    mut recover: impl FnMut(&FaultStorage, usize) -> Result<(), E>,
) {
    let mut moments = vec![disk.fork(0)];
    for step in steps {
        (step.run)(disk).unwrap_or_else(|error| panic!("{}: {error}", step.name));
        moments.push(disk.fork(0));
    }
    for (boundary, moment) in moments.iter().enumerate() {
        for seed in 0..128 {
            let disk = moment.fork(seed);
            disk.crash();
            if let Err(error) = recover(&disk, boundary) {
                panic!("boundary {boundary}, crash seed {seed}: {error:?}");
            }
        }
    }
}

#[test]
fn every_cut_of_a_rename_after_a_barrier_holds_a_whole_table() {
    let disk = FaultStorage::seeded(17);
    let table = Path::new("st/table");
    let part = Path::new("st/table.part");
    let old = vec![0xee; 300];
    let new = (0..600u32).map(|at| (at % 250) as u8 + 1).collect::<Vec<_>>();
    let steps = vec![
        Step { name: "old table", run: Box::new(|d| d.write(table, &old)) },
        Step { name: "directory sync", run: Box::new(|d| d.sync_dir(Path::new("st"))) },
        Step { name: "new table", run: Box::new(|d| d.write_unsynced(part, &new)) },
        Step { name: "barrier", run: Box::new(|d| d.barrier(part)) },
        Step { name: "rename", run: Box::new(|d| d.rename_unsynced(part, table)) },
    ];
    every_cut(&disk, steps, |disk, boundary| {
        if boundary == 0 {
            return Ok(());
        }
        let got = disk.contents(table);
        if got == old || got == new { Ok(()) } else { Err(got.len()) }
    });
}

#[test]
fn every_cut_of_a_write_ahead_log_recovers() {
    let disk = FaultStorage::seeded(19);
    let log = Path::new("wal");
    let record = |value| {
        let payload = [value; 300];
        let mut bytes = Vec::from(payload);
        bytes.extend_from_slice(&blaze_ids::crc32c::crc32c(&payload).to_le_bytes());
        bytes
    };
    let one = record(1);
    let two = record(2);
    let steps = vec![
        Step { name: "first append", run: Box::new(|d| d.append(log, &one)) },
        Step { name: "first sync", run: Box::new(|d| d.sync(log)) },
        Step { name: "directory sync", run: Box::new(|d| d.sync_dir(Path::new("."))) },
        Step { name: "second append", run: Box::new(|d| d.append(log, &two)) },
        Step { name: "second sync", run: Box::new(|d| d.sync(log)) },
    ];
    every_cut(&disk, steps, |disk, boundary| {
        let got = disk.contents(log);
        let mut at = 0;
        let mut valid = 0;
        while let Some(frame) = got.get(at..).and_then(|tail| tail.get(..304)) {
            if blaze_ids::crc32c::crc32c(&frame[..300])
                != u32::from_le_bytes(frame[300..].try_into().unwrap())
            {
                break;
            }
            if frame[..300] != [valid as u8 + 1; 300] {
                return Err("incorrect record");
            }
            valid += 1;
            at += 304;
        }
        if boundary >= 3 && valid < 1 {
            return Err("lost acknowledged record");
        }
        if boundary >= 5 && valid < 2 {
            return Err("lost second acknowledged record");
        }
        Ok(())
    });
}
