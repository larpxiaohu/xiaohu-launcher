# Compare frame timing windows

## Local zone traces

Run a diagnostics build with `XIAOHU_ZONE_TRACE=run.jsonl` to replace that
file with one JSON object per presented frame and an orderly-exit summary.
For per-draw and per-list details also set `XIAOHU_TRACY_FINE=1`. Use matching
settings for both runs. To print summaries to stderr only, set
`XIAOHU_ZONE_TRACE=1`.

    python zone_trace.py run.jsonl --top 20 --hitches 3
    python zone_trace.py --compare base.jsonl candidate.jsonl

Self time excludes nested zones. Total time includes them. CPU time is
charged when a zone closes and GPU time when its timestamps are read back.
Parallel threads and queues can overlap. The report groups like names and
keeps separate threads (by `tid` and name) and queue rows distinct. Hitches
include every site and plot. Compare reports candidate minus base in self
milliseconds per frame across aggregate CPU and each GPU queue.

Frames are written one present late. Means use the summary when available,
including late worker batches, the unfinished tail, frames dropped by the
bounded writer (`dropped_frames`), and invalid GPU timestamp batches discarded
from capture (`rejected_gpu_spans`). Percentiles use recorded frames only
(nearest rank, absent zones count as zero). The first present can lack a frame
time. A worker publishes on its next zone completion after a frame change or
on thread exit. Shutdown collects the calling thread and published results.
Still-private samples on other live threads and a writer blocked past the
250 ms shutdown budget can leave an incomplete trace.

## Presentation logs

Run with Python 3.9 or newer. Give the log, a start (inclusive), an end
(exclusive) and a new output stem. Use the same scene and settings for each run.

    python frame_report.py run.log 2026-01-01T09:00:00-03:00 2026-01-01T12:02:00Z sample
    python -m unittest

This example selects two minutes starting at noon UTC. Both boundaries and
the presentation summary timestamps must include `Z` or a numeric offset
such as `+05:30`. Log timestamps may have up to six fractional digits. The
start and end also accept the seven fractional digits that PowerShell writes
with `[DateTime]::UtcNow.ToString('o')`, preserving the exact boundaries. The
tool compares instants in UTC and writes UTC timestamps ending in `Z`.
It rejects missing offsets, invalid timestamps and empty or reversed intervals.

The CSV keeps individual reports, selected by the timestamp of the presentation
summary. The JSON reports two frame rates:

- `fps` uses the host's logged `ms/frame`, rounded to 0.1 ms. The tool weights
  this value by each report's frame count before converting to FPS. Current
  builds log the average over the whole reporting window; older builds logged
  the last one-second sample in each window.
- `present_fps` divides the number of measured present intervals
  (`present_frames`) by their combined duration in seconds, using the
  microsecond totals directly. Only reports with a positive `total interval`
  count toward `present_frames`. Reports with a missing or zero total still
  contribute to `fps`. Without usable totals, `present_frames` is zero and
  `present_fps` is null.

For example, 60 intervals spanning exactly one second give `present_fps` of
60.00. A logged average of 16.7 ms/frame gives `fps` of 59.88 for that window.
The JSON also gives the median of window P95 values and the largest reported
interval. A full-run P95 cannot be reconstructed from window percentiles.
Boundaries select whole reports.

Optional GPU columns need `XIAOHU_CARD_TIMES=1` and a matching frame count.
The logger lists only the heaviest zones. A missing zone stays unknown and
coverage counts reports containing each metric. Queue waits may overlap.

When the log includes the card-memory summary, the CSV also records per-window
VRAM and shared GPU-memory use and budgets. The JSON reports peak VRAM and
shared-memory use, their peak budget percentages, and per-field coverage.

## Compare host-memory captures

`memory_ab.py` compares two timestamped `memory.csv` files, such as those
produced by the host-memory sampler. It reports medians and tail/boundary
values for private commit, the sampler's resident-memory field, available physical RAM,
system commit headroom, optional host-allocation counters, and paging counters when present:

```powershell
python memory_ab.py before-memory.csv after-memory.csv --json comparison.json
```

The files are compared as independent captures; timestamps are validated and
used to report each capture's duration, not treated as synchronized events.
A positive delta means the after-run value is larger. Private commit is not
pagefile I/O, and the report deliberately does not infer paging without
paging-specific counters or an ETW/WPR trace. The JSON output is created only
when the destination does not already exist.
