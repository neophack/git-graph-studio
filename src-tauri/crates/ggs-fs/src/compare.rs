//! ggs-fs::compare — address-aligned binary comparison for the Hex Compare view
//! (`hexCompare.ts`), streamed and cancellable: both files are read in 4 MiB windows,
//! compared with 64-bit word-aligned fast-skip over equal stretches, and only the coalesced
//! differing byte ranges (`DiffRegion`) cross the IPC bridge. Comparing two multi-gigabyte
//! binaries no longer ships gigabytes of Base64 JSON into the webview or churns the JS heap.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::Instant;

use ggs_base::sink::BatchSink;
use serde::Serialize;

/// Read window per side (8 MiB total RAM regardless of file size).
const WINDOW: usize = 4 * 1024 * 1024;

/// Regions stream in bounded batches so even a high-entropy diff stays responsive.
const REGION_BATCH: usize = 512;

/// One coalesced differing address range `[start, end)`.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HexCompareRegion {
    pub start: u64,
    pub end: u64,
}

/// One streamed event of `hex_compare_scan`.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum HexCompareEvent {
    #[serde(rename_all = "camelCase")]
    Progress {
        scanned: u64,
        total: u64,
        differing_bytes: u64,
    },
    #[serde(rename_all = "camelCase")]
    Regions {
        regions: Vec<HexCompareRegion>,
        differing_bytes: u64,
    },
    #[serde(rename_all = "camelCase")]
    Done {
        differing_bytes: u64,
        region_count: u64,
        elapsed_ms: u64,
        cancelled: bool,
    },
}

/// Cancellation slot for an in-flight binary comparison.
#[derive(Default)]
pub struct HexCompareState {
    generation: ggs_base::cancel::Generation,
}

impl HexCompareState {
    pub fn next(&self) -> u64 {
        self.generation.next()
    }

    pub fn is_current(&self, generation: u64) -> bool {
        self.generation.is_current(generation)
    }

    pub fn cancel(&self) {
        self.generation.cancel();
    }
}

fn read_window(file: &mut File, buf: &mut [u8], path: &Path) -> Result<usize, String> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Ok(filled)
}

/// Compare two files address-by-address, coalescing differing runs separated by fewer than
/// `coalesce` equal bytes into one `HexCompareRegion`. Streams regions and progress via
/// `sink` and checks `cancel()` at every 4 MiB window boundary.
pub fn compare_files(
    left_path: &Path,
    right_path: &Path,
    coalesce: u64,
    cancel: &dyn Fn() -> bool,
    sink: &mut dyn BatchSink<HexCompareEvent>,
) -> Result<(), String> {
    let started = Instant::now();
    let mut left_file =
        File::open(left_path).map_err(|e| format!("{}: {e}", left_path.display()))?;
    let mut right_file =
        File::open(right_path).map_err(|e| format!("{}: {e}", right_path.display()))?;
    let left_size = left_file.metadata().map_err(|e| e.to_string())?.len();
    let right_size = right_file.metadata().map_err(|e| e.to_string())?.len();
    let common = left_size.min(right_size);

    let mut left_buf = vec![0u8; WINDOW];
    let mut right_buf = vec![0u8; WINDOW];
    let mut pending: Vec<HexCompareRegion> = Vec::new();
    let mut differing_bytes: u64 = 0;
    let mut region_count: u64 = 0;
    let mut run_start: Option<u64> = None;
    let mut run_end: u64 = 0;
    let mut offset: u64 = 0;
    let mut cancelled = false;

    macro_rules! flush_pending {
        () => {
            if !pending.is_empty() {
                if !sink.send(HexCompareEvent::Regions {
                    regions: std::mem::take(&mut pending),
                    differing_bytes,
                }) {
                    return Ok(());
                }
            }
        };
    }

    macro_rules! close_run {
        () => {
            if let Some(start) = run_start.take() {
                pending.push(HexCompareRegion {
                    start,
                    end: run_end,
                });
                region_count += 1;
                if pending.len() >= REGION_BATCH {
                    flush_pending!();
                }
            }
        };
    }

    while offset < common {
        if cancel() {
            cancelled = true;
            break;
        }
        let want = ((common - offset) as usize).min(WINDOW);
        let n_left = read_window(&mut left_file, &mut left_buf[..want], left_path)?;
        let n_right = read_window(&mut right_file, &mut right_buf[..want], right_path)?;
        let len = n_left.min(n_right);
        if len == 0 {
            break;
        }

        let a = &left_buf[..len];
        let b = &right_buf[..len];
        let mut i = 0usize;

        // Fast path: skip equal 8-byte words at memory bandwidth speed.
        while i + 8 <= len {
            let wa = u64::from_ne_bytes(a[i..i + 8].try_into().unwrap());
            let wb = u64::from_ne_bytes(b[i..i + 8].try_into().unwrap());
            if wa == wb {
                if let Some(_) = run_start {
                    let at = offset + i as u64;
                    if at >= run_end && at - run_end >= coalesce {
                        close_run!();
                    } else if at + 8 >= run_end && (at + 8) - run_end >= coalesce {
                        close_run!();
                    }
                }
                i += 8;
                continue;
            }
            // At least one byte in this 8-byte word differs: inspect byte-by-byte.
            for k in 0..8 {
                let at = offset + (i + k) as u64;
                if a[i + k] != b[i + k] {
                    if run_start.is_some() && at - run_end >= coalesce {
                        close_run!();
                    }
                    differing_bytes += 1;
                    if run_start.is_none() {
                        run_start = Some(at);
                    }
                    run_end = at + 1;
                } else if run_start.is_some() && at - run_end >= coalesce {
                    close_run!();
                }
            }
            i += 8;
        }

        // Tail bytes (< 8).
        while i < len {
            let at = offset + i as u64;
            if a[i] != b[i] {
                if run_start.is_some() && at - run_end >= coalesce {
                    close_run!();
                }
                differing_bytes += 1;
                if run_start.is_none() {
                    run_start = Some(at);
                }
                run_end = at + 1;
            } else if run_start.is_some() && at - run_end >= coalesce {
                close_run!();
            }
            i += 1;
        }

        offset += len as u64;
        flush_pending!();
        if !sink.send(HexCompareEvent::Progress {
            scanned: offset,
            total: common,
            differing_bytes,
        }) {
            return Ok(());
        }
    }

    if !cancelled {
        close_run!();
        if left_size != right_size {
            let max_size = left_size.max(right_size);
            pending.push(HexCompareRegion {
                start: common,
                end: max_size,
            });
            region_count += 1;
            differing_bytes += max_size - common;
        }
        flush_pending!();
    }

    sink.send(HexCompareEvent::Done {
        differing_bytes,
        region_count,
        elapsed_ms: started.elapsed().as_millis() as u64,
        cancelled,
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ggs_base::sink::VecSink;

    fn run(left: &[u8], right: &[u8], coalesce: u64) -> (Vec<HexCompareRegion>, u64, bool) {
        let dir = tempfile::tempdir().unwrap();
        let l = dir.path().join("left.bin");
        let r = dir.path().join("right.bin");
        std::fs::write(&l, left).unwrap();
        std::fs::write(&r, right).unwrap();
        let mut sink = VecSink(Vec::new());
        compare_files(&l, &r, coalesce, &|| false, &mut sink).unwrap();
        let mut regions = Vec::new();
        let mut done_diff = 0;
        let mut cancelled = false;
        for ev in sink.0 {
            match ev {
                HexCompareEvent::Regions { regions: batch, .. } => regions.extend(batch),
                HexCompareEvent::Done {
                    differing_bytes,
                    cancelled: c,
                    ..
                } => {
                    done_diff = differing_bytes;
                    cancelled = c;
                }
                HexCompareEvent::Progress { .. } => {}
            }
        }
        (regions, done_diff, cancelled)
    }

    #[test]
    fn identical_files_yield_zero_regions() {
        let data = vec![0xABu8; 4096];
        let (regions, diff, cancelled) = run(&data, &data, 16);
        assert!(regions.is_empty());
        assert_eq!(diff, 0);
        assert!(!cancelled);
    }

    #[test]
    fn coalesces_nearby_diffs_and_splits_distant_ones() {
        let left = vec![0u8; 100];
        let mut right = left.clone();
        right[10] = 1;
        right[20] = 2; // gap is 9 (< 16) => merged into [10, 21)
        right[60] = 3; // gap is 39 (>= 16) => separate [60, 61)
        let (regions, diff, _) = run(&left, &right, 16);
        assert_eq!(
            regions,
            vec![
                HexCompareRegion { start: 10, end: 21 },
                HexCompareRegion { start: 60, end: 61 },
            ]
        );
        assert_eq!(diff, 3);
    }

    #[test]
    fn size_mismatch_appends_tail_region() {
        let left = vec![1u8; 32];
        let right = vec![1u8; 50];
        let (regions, diff, _) = run(&left, &right, 16);
        assert_eq!(regions, vec![HexCompareRegion { start: 32, end: 50 }]);
        assert_eq!(diff, 18);
    }

    #[test]
    fn multi_window_comparison_handles_boundary_coalescing() {
        let left = vec![0u8; WINDOW + 64];
        let mut right = left.clone();
        right[WINDOW - 2] = 0xFF;
        right[WINDOW + 2] = 0xEE; // gap = 3 < 16 across 4 MiB window boundary
        let (regions, diff, _) = run(&left, &right, 16);
        assert_eq!(
            regions,
            vec![HexCompareRegion {
                start: (WINDOW - 2) as u64,
                end: (WINDOW + 3) as u64
            }]
        );
        assert_eq!(diff, 2);
    }
}
