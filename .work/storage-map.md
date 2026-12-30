# Storage seam map (stage 1)

Branch `std-own-allocapi`; main worktree `/home/cnf3rd/repos/blaze`. The retired language and `blaze-effects` are gone. Counts and file:line evidence are remeasured from this checkout. The `.work` files are untracked.

## Effect submitters

Rows below include every remaining `blaze_core::EffectKind`. `Production` is a real constructor in non-test Rust; `test-only` includes core conformance helpers, simulation tests and CAS/session tests. Exhaustive match arms are not submitters. The two removed variants had zero constructors in either column; their completion kinds and native/simulation handlers were removed. `ReadInto`, `ReadMany`, `WriteFrom`, `WriteMany` have core tests but no live CAS constructor at this revision; the old handoff’s historical counts do not describe this checkout.

| Effect | Production submitters | Test-only submitters |
|---|---|---|
| `ReadAll` | `blaze-cas/src/plain/core.rs:5480,15566,16426`<br>`blaze-core/src/request/handler.rs:638` | `blaze-cas/src/plain/bottom_tests.rs:498,768,844,927`<br>`blaze-core/src/conform/fs.rs:245`<br>`blaze-core/src/sim/every_cut.rs:1277`<br>`blaze-core/src/sim/seeds/tests.rs:108`<br>`blaze-core/src/tests.rs:95,101,105,114,136,228,231,730,1963,2280,2284` |
| `Read` | `blaze-cas/src/plain/bottom.rs:565,1059,1067,1292`<br>`blaze-cas/src/plain/core.rs:15496,15639,16443`<br>`blaze-cas/src/plain/driven.rs:1392`<br>`blaze-core/src/request/handler.rs:518,556` | `blaze-core/src/tests.rs:131,2220,2243,2248` |
| `ReadInto` | — | `blaze-core/src/sim.rs:6369`<br>`blaze-core/src/tests.rs:706,749,830,1579,1755` |
| `ReadMany` | — | `blaze-core/src/tests.rs:1662` |
| `WriteFrom` | — | `blaze-core/src/sim.rs:6380`<br>`blaze-core/src/sim/every_cut.rs:639`<br>`blaze-core/src/sim/world.rs:790,1060,1148`<br>`blaze-core/src/tests.rs:714` |
| `ReadLink` | — | `blaze-core/src/conform/fs.rs:249` |
| `Append` | `blaze-cas/src/plain/core.rs:5436,13820`<br>`blaze-core/src/request/handler.rs:448` | `blaze-core/src/sim.rs:4432,4438,4444,4519,4549,4588,4594,4678,4690,4805,5226,5587,6122,6145,6336,6354`<br>`blaze-core/src/sim/every_cut.rs:1214,1220,1330,1542`<br>`blaze-core/src/sim/host/dir_names/tests.rs:110,214,262`<br>`blaze-core/src/sim/seeds/tests.rs:135,423,454,462`<br>`blaze-core/src/sim/world.rs:1116`<br>`blaze-core/src/tests.rs:103,134` |
| `Sync` | `blaze-cas/src/plain/bottom.rs:642,1417,1480`<br>`blaze-cas/src/plain/core.rs:14998,16269`<br>`blaze-cas/src/plain/driven/extent_write.rs:171` | `blaze-cas/src/plain/extent_tests.rs:364`<br>`blaze-cas/src/plain/phase_commit_tests.rs:2000`<br>`blaze-core/src/sim.rs:4434,4540,4697,4807,4872,5090,5228,6079,6082,6086,6107,6110`<br>`blaze-core/src/sim/every_cut.rs:1216,1222,1333,1544`<br>`blaze-core/src/sim/host/dir_names/tests.rs:111,215,263`<br>`blaze-core/src/sim/seeds/tests.rs:138,429`<br>`blaze-core/src/tests.rs:132,728,1962`<br>`blaze-core/src/threads/opening.rs:108,233` |
| `Barrier` | `blaze-cas/src/plain/bottom.rs:1090`<br>`blaze-cas/src/plain/core.rs:9189,12309,14320,14998,15326,15555,16152,16208`<br>`blaze-cas/src/plain/driven.rs:1660` | `blaze-core/src/sim.rs:4590,4684,4696,4727,6108`<br>`blaze-core/src/sim/every_cut.rs:1445,1545`<br>`blaze-core/src/sim/world.rs:989`<br>`blaze-core/src/tests.rs:143,144`<br>`blaze-core/src/threads/opening.rs:221` |
| `WriteBack` | — | `blaze-core/src/sim.rs:4592,5147,5157,6109`<br>`blaze-core/src/tests.rs:139,140` |
| `SyncDir` | `blaze-cas/src/plain/bottom.rs:647`<br>`blaze-cas/src/plain/core.rs:13913,15561`<br>`blaze-core/src/request/handler.rs:1543` | `blaze-core/src/sim.rs:4436,4574,4671,4722,5093,5207,5231`<br>`blaze-core/src/sim/every_cut.rs:1217,1440,1546`<br>`blaze-core/src/sim/host/dir_names/tests.rs:51,112,216,264`<br>`blaze-core/src/sim/host/tests.rs:668`<br>`blaze-core/src/tests.rs:141` |
| `Truncate` | `blaze-cas/src/plain/bottom.rs:641`<br>`blaze-cas/src/plain/core.rs:9055,13826,15545`<br>`blaze-cas/src/plain/driven/extent_write.rs:58`<br>`blaze-core/src/request/handler.rs:429` | `blaze-cas/src/plain/tests.rs:1661`<br>`blaze-core/src/sim.rs:4572,4573,4670,6129,6189,6209`<br>`blaze-core/src/sim/seeds/tests.rs:130`<br>`blaze-core/src/sim/world.rs:1130`<br>`blaze-core/src/tests.rs:130`<br>`blaze-core/src/threads/opening.rs:179` |
| `Write` | `blaze-cas/src/plain/core.rs:15420`<br>`blaze-core/src/request/handler.rs:924` | `blaze-cas/src/plain/bottom_tests.rs:488,819,826,833,851,853,865,886`<br>`blaze-cas/src/plain/tests.rs:2226,2274`<br>`blaze-core/src/conform/fs.rs:213`<br>`blaze-core/src/sim.rs:4538,4721,4858,4892,4926,4927,4928,5033,5048,5302,6331`<br>`blaze-core/src/sim/every_cut.rs:1326,1439`<br>`blaze-core/src/sim/host/dir_names/tests.rs:261`<br>`blaze-core/src/sim/host/tests.rs:464`<br>`blaze-core/src/sim/seeds/tests.rs:141`<br>`blaze-core/src/sim/world.rs:1139`<br>`blaze-core/src/tests.rs:63,91,229,417,506,507,722,738,826,918,1127,1136,1190,1273,1602,1651`<br>`blaze-core/src/wait/tests.rs:240` |
| `WriteUnsynced` | `blaze-cas/src/plain/core.rs:5378,13807,13937`<br>`blaze-cas/src/plain/driven.rs:1659` | `blaze-cas/src/plain/bottom_tests.rs:766,797,901`<br>`blaze-core/src/sim.rs:4725,5078,5132`<br>`blaze-core/src/sim/every_cut.rs:1443`<br>`blaze-core/src/sim/world.rs:1133`<br>`blaze-core/src/tests.rs:212,227,237,2271,2275` |
| `List` | `blaze-cas/src/plain/core.rs:9414,15482,15693,16517` | `blaze-cas/src/plain/bottom_tests.rs:930`<br>`blaze-cas/src/plain/cleanup_tests.rs:422`<br>`blaze-cas/src/plain/index_tests.rs:176`<br>`blaze-cas/src/plain/tests.rs:2142`<br>`blaze-core/src/conform/fs.rs:233`<br>`blaze-core/src/sim.rs:4988`<br>`blaze-core/src/sim/host/tests.rs:661`<br>`blaze-core/src/tests.rs:122,125,947` |
| `WriteAt` | `blaze-cas/src/plain/bottom.rs:1176,1198,1223,1242,1256,1452,1577`<br>`blaze-cas/src/plain/core.rs:8451,8464,8490,8814,8948,8965,8978,13828,13951,13970,15815,16136`<br>`blaze-cas/src/plain/driven/extent_write.rs:120`<br>`blaze-core/src/request/handler.rs:1448` | `blaze-cas/src/plain/bottom_tests.rs:686,697,785,802`<br>`blaze-cas/src/plain/extent_tests.rs:377,378`<br>`blaze-core/src/sim.rs:4861,4905,5145,5152,6123,6160,6211,6232`<br>`blaze-core/src/sim/world.rs:1127`<br>`blaze-core/src/tests.rs:108,123` |
| `Rename` | `blaze-core/src/request/handler.rs:1522`<br>`blaze-session/src/reserve.rs:196,215` | `blaze-core/src/conform/fs.rs:229`<br>`blaze-core/src/sim.rs:4896,5007,5176,6264`<br>`blaze-core/src/sim/world.rs:1142`<br>`blaze-core/src/tests.rs:116,124,951` |
| `RenameUnsynced` | `blaze-cas/src/plain/core.rs:5406,9224,13894`<br>`blaze-core/src/request/handler.rs:683` | `blaze-cas/src/plain/bottom_tests.rs:767`<br>`blaze-core/src/sim.rs:4731,5177,5205,5227,6263`<br>`blaze-core/src/sim/every_cut.rs:1448`<br>`blaze-core/src/sim/world.rs:555,933,1136`<br>`blaze-core/src/tests.rs:230,233,235` |
| `Mode` | — | `blaze-core/src/sim.rs:4894,6143`<br>`blaze-core/src/tests.rs:115,741` |
| `Seal` | — | `blaze-core/src/sim.rs:6102`<br>`blaze-core/src/tests.rs:739` |
| `Private` | — | `blaze-core/src/sim.rs:4921` |
| `Times` | — | `blaze-core/src/sim.rs:4963,5006,5011`<br>`blaze-core/src/tests.rs:942,945,949,957` |
| `Clone` | — | `blaze-core/src/sim.rs:5135,5463,5487`<br>`blaze-core/src/tests.rs:93` |
| `CopyData` | `blaze-core/src/request/handler.rs:899` | — |
| `Link` | — | `blaze-core/src/sim.rs:5464,5486`<br>`blaze-core/src/tests.rs:94,106` |
| `Stat` | `blaze-cas/src/plain/driven.rs:1391`<br>`blaze-core/src/request/handler.rs:482,606,709,1286` | `blaze-core/src/conform/fs.rs:237`<br>`blaze-core/src/sim.rs:4987`<br>`blaze-core/src/sim/host/tests.rs:662,675`<br>`blaze-core/src/tests.rs:96,97,98,121,145,232,234,239,944,946,959,1080,2179,2191,2236` |
| `Lstat` | — | `blaze-core/src/conform/fs.rs:241` |
| `Remove` | `blaze-cas/src/plain/core.rs:8745,9126,11745,11756,13874,14002,14037,16035,16408`<br>`blaze-cas/src/plain/driven/extent_write.rs:287`<br>`blaze-core/src/request/handler.rs:750`<br>`blaze-session/src/reserve.rs:268` | `blaze-cas/src/plain/bottom_tests.rs:567`<br>`blaze-cas/src/plain/phase_commit_tests.rs:1576,1617`<br>`blaze-core/src/conform/fs.rs:225`<br>`blaze-core/src/sim/host/dir_names/tests.rs:217`<br>`blaze-core/src/sim/host/tests.rs:465`<br>`blaze-core/src/tests.rs:99,100,1753` |
| `Lock` | `blaze-cas/src/plain/bottom.rs:558`<br>`blaze-cas/src/plain/core.rs:12377,16037,16088`<br>`blaze-cas/src/plain/driven.rs:1741`<br>`blaze-core/src/request/handler.rs:846` | `blaze-core/src/sim.rs:6261,6300`<br>`blaze-core/src/tests.rs:859` |
| `Unlock` | `blaze-cas/src/plain/bottom.rs:631`<br>`blaze-cas/src/plain/core.rs:13984`<br>`blaze-cas/src/plain/driven.rs:1796`<br>`blaze-core/src/request/handler.rs:228,854,876` | `blaze-core/src/sim.rs:6301`<br>`blaze-core/src/tests.rs:863,865` |
| `Watch` | — | `blaze-core/src/sim.rs:5298,5387,5412,5426`<br>`blaze-core/src/tests.rs:1079,1129,1192` |
| `Journal` | — | `blaze-core/src/sim/journal.rs:557,674`<br>`blaze-core/src/threads.rs:2132` |
| `Unwatch` | — | `blaze-core/src/sim.rs:5303,5389,5415,5432`<br>`blaze-core/src/sim/journal.rs:569`<br>`blaze-core/src/tests.rs:107,1107,1167,1230` |
| `Stamp` | — | `blaze-core/src/sim/journal.rs:615`<br>`blaze-core/src/tests.rs:520,521,522` |
| `Entries` | `blaze-core/src/request/handler.rs:731` | `blaze-core/src/sim/journal.rs:616`<br>`blaze-core/src/tests.rs:427,428,429,430,630` |
| `Flush` | — | `blaze-core/src/sim.rs:5430,5431`<br>`blaze-core/src/tests.rs:1039,1205,1206,1230` |
| `Timer` | `blaze-cas/src/plain/core.rs:16071`<br>`blaze-core/src/request/handler.rs:1193` | `blaze-cas/src/plain/tests.rs:422`<br>`blaze-core/src/sim.rs:5582,5583,5584,5585,5586`<br>`blaze-core/src/sim/every_cut.rs:1723`<br>`blaze-core/src/sim/host/tests.rs:129,380`<br>`blaze-core/src/sim/wake.rs:314`<br>`blaze-core/src/tests.rs:1000,1005`<br>`blaze-core/src/wait/tests.rs:233` |
| `Map` | `blaze-cas/src/plain/bottom.rs:1087`<br>`blaze-cas/src/plain/core.rs:4720,5481,9157`<br>`blaze-cas/src/plain/driven.rs:724` | `blaze-cas/src/plain/bottom_tests.rs:799`<br>`blaze-core/src/tests.rs:1285,1536,1537,1542` |
| `MapWrite` | `blaze-cas/src/plain/driven/extent_write.rs:213`<br>`blaze-session/src/reserve.rs:147` | `blaze-core/src/sim/every_cut.rs:642` |
| `Spawn` | — | `blaze-core/src/sim.rs:5547,5548,5549,5550,5618`<br>`blaze-core/src/tests.rs:1274,1440` |
| `Kill` | — | `blaze-core/src/sim.rs:5551,5552,5569,5619` |
| `Listen` | `blaze-core/src/request/handler.rs:952` | `blaze-core/src/sim.rs:5635,5740,5823,5922,6035,6049,6052`<br>`blaze-core/src/sim/every_cut.rs:1623`<br>`blaze-core/src/tests.rs:1275,1794` |
| `Unlisten` | `blaze-core/src/request/handler.rs:313` | `blaze-core/src/sim.rs:5718,5768,6027,6057,6058`<br>`blaze-core/src/tests.rs:1318,1900` |
| `Connect` | `blaze-core/src/request/handler.rs:1026` | `blaze-core/src/sim.rs:5641,6048`<br>`blaze-core/src/tests.rs:1290,1800` |
| `Recv` | `blaze-core/src/request/handler.rs:1110` | `blaze-core/src/sim.rs:5663,5698,5753,5767,6012`<br>`blaze-core/src/sim/every_cut.rs:1637`<br>`blaze-core/src/tests.rs:1306,1327,1834,1877` |
| `Send` | `blaze-core/src/request/handler.rs:1064` | `blaze-core/src/sim.rs:5671,5677,5846`<br>`blaze-core/src/tests.rs:1310,1833,1878` |
| `Hangup` | `blaze-core/src/request/handler.rs:997,1036,1165` | `blaze-core/src/sim.rs:5685,5766,5871,6027`<br>`blaze-core/src/tests.rs:1325,1866,1867,1879,1898,1899`<br>`blaze-core/src/threads.rs:2633` |
| `Bind` | — | `blaze-core/src/sim/host/tests.rs:80,81,195,206,771,772,832,837,842,847`<br>`blaze-core/src/tests.rs:1981,1982,2144,2154` |
| `SendTo` | — | `blaze-core/src/sim/host/tests.rs:107,118,207,208,787,794,873,896`<br>`blaze-core/src/tests.rs:2050` |
| `RecvFrom` | — | `blaze-core/src/sim/host/tests.rs:97,160,793,871,872,893,894,895`<br>`blaze-core/src/tests.rs:2042` |
| `Unbind` | `blaze-core/src/request/handler.rs:223` | `blaze-core/src/sim/host/tests.rs:167,209`<br>`blaze-core/src/tests.rs:2056` |
| `Resolve` | — | `blaze-core/src/sim/host/tests.rs:740,741,742` |
| `ReadStdin` | — | `blaze-core/src/sim/host/tests.rs:267,286`<br>`blaze-core/src/tests.rs:1988` |
| `WriteOut` | — | `blaze-core/src/sim/host/tests.rs:259`<br>`blaze-core/src/tests.rs:1987`<br>`blaze-core/src/threads.rs:2618` |
| `Now` | — | `blaze-core/src/sim/host/tests.rs:360,387`<br>`blaze-core/src/tests.rs:1983` |
| `Random` | `blaze-core/src/request/handler.rs:1218` | `blaze-core/src/sim/host/tests.rs:361,362,388`<br>`blaze-core/src/tests.rs:1984,1985` |
| `Roots` | — | `blaze-core/src/tests.rs:580` |
| `MakeDir` | `blaze-core/src/request/handler.rs:772` | `blaze-core/src/conform/fs.rs:217`<br>`blaze-core/src/sim/host/dir_names/tests.rs:64,109,164,212`<br>`blaze-core/src/sim/host/tests.rs:458,658,663,664`<br>`blaze-core/src/tests.rs:1986,2060,2063` |
| `RemoveDir` | `blaze-core/src/request/handler.rs:794` | `blaze-core/src/conform/fs.rs:221`<br>`blaze-core/src/sim/host/dir_names/tests.rs:166,218`<br>`blaze-core/src/sim/host/tests.rs:462,673`<br>`blaze-core/src/tests.rs:2061,2062` |
| `Ancestors` | — | `blaze-core/src/tests.rs:292,378` |
| `Above` | — | `blaze-core/src/tests.rs:317,322,327,328` |
| `Allocate` | `blaze-cas/src/plain/driven/extent_write.rs:68` | `blaze-core/src/tests.rs:2175,2187`<br>`blaze-core/src/threads/opening.rs:190` |
| `Discard` | — | `blaze-core/src/tests.rs:2227` |
| `ReadAdvise` | — | `blaze-core/src/tests.rs:2254,2258` |
| `Swap` | — | `blaze-core/src/tests.rs:2278,2288` |
| `WriteMany` | — | `blaze-core/src/tests.rs:2203,2212` |
| `TruncateExisting` | `blaze-core/src/request/handler.rs:431,821`<br>`blaze-session/src/reserve.rs:254` | `blaze-core/src/sim.rs:6158,6171,6188`<br>`blaze-core/src/sim/world.rs:662,921,1123` |
| `SyncExisting` | `blaze-core/src/request/handler.rs:1483`<br>`blaze-session/src/reserve.rs:201,210` | `blaze-core/src/sim.rs:6159,6173,6216,6221`<br>`blaze-core/src/sim/world.rs:261,925,1120` |
| `Prewarm` (deleted) | — | — |
| `Pressure` (deleted) | — | — |

## Sim methods used outside blaze-core

The following are public `Sim` methods or `Driver` trait methods invoked on `Sim`; `new` is the constructor. `settle` is a free helper, not a Sim method. `waker` has no external call in this checkout. The `Driver` trait’s `submit/poll/in_flight/now/wall_ns/boot/waker` are distinguished from the inherent methods; `Sim::wall_ns` is also an inherent method.

| Method | External test users |
|---|---|
| `advance` | `blaze-cas/src/plain/beside_tests.rs:71,73,76`<br>`blaze-cas/src/plain/budget_tests.rs:250,351,373,399,435,563,611,657,735,872,933,956,978,1001,1020,1055,1132,1141,1150,1187,1196,1207,1350,1366,1385,1411,1422,1480,1504`<br>`blaze-cas/src/plain/cleanup_tests.rs:503,516,519,521,640`<br>`blaze-cas/src/plain/concurrent_compact_tests.rs:718,864`<br>`blaze-cas/src/plain/core.rs:2128,17619`<br>`blaze-cas/src/plain/enospc_gc_tests.rs:659,688,706,708,733,735,816,834,1105`<br>`blaze-cas/src/plain/extent_tests/recovery.rs:285`<br>`blaze-cas/src/plain/index_tests.rs:268,270,273,284,299,302,309,312`<br>`blaze-cas/src/plain/lazy_tests.rs:210,213`<br>`blaze-cas/src/plain/lent_tests.rs:307,318,320,330,370,429`<br>`blaze-cas/src/plain/phase_commit_tests.rs:418,427,941,953,2126,2371,2437,2621,2654,2691,2739,2778,2819,2957,3616`<br>`blaze-cas/src/plain/reserved_tag_tests.rs:115,117,122`<br>`blaze-cas/src/plain/segment_cap_recovery_tests.rs:707,1031,2036,2576`<br>`blaze-cas/src/plain/segment_resurrect_tests.rs:425,500,1337`<br>`blaze-cas/src/plain/tests.rs:1814,5405,5547,5746`<br>`blaze-session/src/build/tests.rs:593,597,1953,1957,2525,3051,3055`<br>`blaze-session/src/test_cache.rs:4800,4804` |
| `boot` | `blaze-cas/src/plain/bottom_tests.rs:443,737`<br>`blaze-cas/src/plain/extent_tests.rs:457` |
| `bytes_written` | `blaze-cas/src/plain/segment_cap_recovery_tests.rs:720,725` |
| `change` | `blaze-cas/src/machine.rs:911`<br>`blaze-cas/src/plain/core.rs:2124`<br>`blaze-cas/src/plain/extent_tests.rs:314,316,354,584`<br>`blaze-cas/src/plain/lazy_tests.rs:131`<br>`blaze-cas/src/plain/segment_cap_recovery_tests.rs:443,456,1244,1329,2519,2545`<br>`blaze-cas/src/plain/sidecar_tests.rs:795`<br>`blaze-cas/src/plain/tests.rs:5587,5637,5739` |
| `contents` | `blaze-cas/src/machine.rs:954,976,1010`<br>`blaze-cas/src/plain/cleanup_tests.rs:431`<br>`blaze-cas/src/plain/core.rs:2146,2157`<br>`blaze-cas/src/plain/driven.rs:2233,2743,2779,2802,2811`<br>`blaze-cas/src/plain/extent_tests.rs:302,311,360,388,526,552,562`<br>`blaze-cas/src/plain/extent_tests/recovery.rs:62,108,192,199`<br>`blaze-cas/src/plain/frontier_tests.rs:60,102,153`<br>`blaze-cas/src/plain/index_tests.rs:185`<br>`blaze-cas/src/plain/lazy_tests.rs:127`<br>`blaze-cas/src/plain/phase_commit_tests.rs:1915`<br>`blaze-cas/src/plain/segment_cap_recovery_tests.rs:439,595,688,911,1242,1327,2517,2523,2538`<br>`blaze-cas/src/plain/segment_resurrect_tests.rs:314,893,920,943,964,999,1165,1216,1423,1448,1485`<br>`blaze-cas/src/plain/sidecar_tests.rs:171,178,206,216,364,394,405,473,513,688,694,790,894`<br>`blaze-cas/src/plain/tests.rs:724,769,781,847,1267,1539,1549,1785,1793,2143,2278,4196,4275,5223,5586,5626,5718`<br>`blaze-session/src/reserve.rs:391` |
| `crash` | `blaze-cas/src/machine.rs:975,1008`<br>`blaze-cas/src/plain/aligned_tests.rs:230`<br>`blaze-cas/src/plain/arena_tests.rs:432,939`<br>`blaze-cas/src/plain/bottom_tests.rs:225,516,838,859,920`<br>`blaze-cas/src/plain/budget_tests.rs:598,662`<br>`blaze-cas/src/plain/cleanup_tests.rs:647`<br>`blaze-cas/src/plain/concurrent_compact_tests.rs:526,859`<br>`blaze-cas/src/plain/core.rs:2156`<br>`blaze-cas/src/plain/driven.rs:2232,2243,2345,2746`<br>`blaze-cas/src/plain/enospc_gc_tests.rs:540,996`<br>`blaze-cas/src/plain/extent_tests/recovery.rs:110,191,254,359`<br>`blaze-cas/src/plain/phase_commit_tests.rs:206,740,2209,2244,3404,3413,3614`<br>`blaze-cas/src/plain/pointer_tests.rs:113`<br>`blaze-cas/src/plain/root_commit_tests.rs:195,283`<br>`blaze-cas/src/plain/segment_cap_recovery_tests.rs:452,1081`<br>`blaze-cas/src/plain/segment_resurrect_tests.rs:914,915,974,976,1386,1387,1466,1513,1636`<br>`blaze-cas/src/plain/sidecar_tests.rs:584,644,718,939`<br>`blaze-cas/src/plain/snapshot_tests.rs:306`<br>`blaze-cas/src/plain/tests.rs:548,1143,1262,1485,1657,1717,1978,2007,2053,2079,2129,3318,3643,4179,4273,4319,4364,4490,4509`<br>`blaze-cli-store-ops/src/code_store_tests.rs:393`<br>`blaze-session/src/build/tests.rs:2408`<br>`blaze-session/src/reserve.rs:390` |
| `delete` | `blaze-cas/src/plain/driven.rs:2063`<br>`blaze-cas/src/plain/enospc_gc_tests.rs:1000`<br>`blaze-cas/src/plain/extent_tests.rs:309`<br>`blaze-cas/src/plain/lazy_tests.rs:216`<br>`blaze-cas/src/plain/phase_commit_tests.rs:874`<br>`blaze-cas/src/plain/segment_cap_recovery_tests.rs:436,1443`<br>`blaze-cas/src/plain/segment_resurrect_tests.rs:498`<br>`blaze-cas/src/plain/sidecar_tests.rs:357,393,466` |
| `exists` | `blaze-cas/src/machine.rs:1009,1011`<br>`blaze-cas/src/plain/core.rs:2144`<br>`blaze-cas/src/plain/driven.rs:2744,2781`<br>`blaze-cas/src/plain/enospc_gc_tests.rs:999,1001`<br>`blaze-cas/src/plain/extent_tests.rs:352,477,483`<br>`blaze-cas/src/plain/extent_tests/recovery.rs:106,292,305,309,313`<br>`blaze-cas/src/plain/phase_commit_tests.rs:2966`<br>`blaze-cas/src/plain/segment_resurrect_tests.rs:311,430,504,890,917,940,961,998,1213,1341,1389,1420,1445,1477,1515`<br>`blaze-cas/src/plain/sidecar_tests.rs:205,215,889,893,1058`<br>`blaze-cas/src/plain/tests.rs:720,766,778,1874,1883,2468,2479`<br>`blaze-session/src/reserve.rs:391,445` |
| `fail_syncs` | `blaze-cas/src/plain/extent_tests/recovery.rs:161`<br>`blaze-cas/src/plain/phase_commit_tests.rs:3623`<br>`blaze-cas/src/plain/segment_resurrect_tests.rs:877,1362` |
| `fill` | `blaze-cas/src/machine.rs:1058`<br>`blaze-cas/src/plain/enospc_gc_tests.rs:422,546`<br>`blaze-cas/src/plain/extent_tests/recovery.rs:160`<br>`blaze-cas/src/plain/sidecar_tests.rs:690` |
| `hold_lock` | `blaze-cas/src/plain/lock_wait_tests.rs:92` |
| `in_flight` | `blaze-cas/src/plain/bottom_tests.rs:431,725`<br>`blaze-cas/src/plain/budget_tests.rs:89`<br>`blaze-cas/src/plain/cleanup_tests.rs:314,345,360`<br>`blaze-cas/src/plain/concurrent_compact_tests.rs:231`<br>`blaze-cas/src/plain/core.rs:1999,4039,17502`<br>`blaze-cas/src/plain/driven.rs:666,1383,1670,1747,1800,2259,2322,2379,2394`<br>`blaze-cas/src/plain/extent_tests.rs:418,445`<br>`blaze-cas/src/plain/index_tests.rs:135`<br>`blaze-cas/src/plain/lock_wait_tests.rs:65`<br>`blaze-cas/src/plain/phase_commit_tests.rs:59,1057,1069,1124,1880,1886,2547,3468,3587,3599`<br>`blaze-cas/src/plain/pointer_tests.rs:187`<br>`blaze-cas/src/plain/segment_cap_recovery_tests.rs:403,832,1611`<br>`blaze-cas/src/plain/segment_resurrect_tests.rs:196,832,861,899,949,1370,1430,1615`<br>`blaze-cas/src/plain/sidecar_tests.rs:811,874,993,1021`<br>`blaze-cas/src/plain/tests.rs:359,412,1469,1931,1938,3626,5184` |
| `mkdir` | `blaze-cas/src/plain/driven.rs:2065` |
| `new` | `blaze-cas/src/machine.rs:910,961,990,1016,1057,1083`<br>`blaze-cas/src/plain/aligned_tests.rs:109,126,137,158,171,186,216`<br>`blaze-cas/src/plain/arena_tests.rs:466,580,668,717,780,781,828,829,999,1111,1149`<br>`blaze-cas/src/plain/beside_tests.rs:36`<br>`blaze-cas/src/plain/bottom_tests.rs:240,548,561,581,600,760,792,812,877`<br>`blaze-cas/src/plain/budget_tests.rs:158,215,248,341,430,529,603,667,731,869,924,1119,1175,1343,1400,1475,1547,1583`<br>`blaze-cas/src/plain/cleanup_tests.rs:170`<br>`blaze-cas/src/plain/concurrent_compact_tests.rs:410,532`<br>`blaze-cas/src/plain/core.rs:2061,2088,4034,17557,17584,17611,17704,17752`<br>`blaze-cas/src/plain/driven.rs:2046,2059,2089,2170,2206,2251,2363,2453,2568,2683,2828`<br>`blaze-cas/src/plain/enospc_gc_tests.rs:380,621,951,1071,1285`<br>`blaze-cas/src/plain/extent_tests.rs:58,142,180,221,243,262,277,300,305,466,510,537,570`<br>`blaze-cas/src/plain/extent_tests/recovery.rs:82,153,186,213,219,245,268,323,374`<br>`blaze-cas/src/plain/frontier_tests.rs:46,87,132`<br>`blaze-cas/src/plain/handle.rs:674`<br>`blaze-cas/src/plain/index_tests.rs:227`<br>`blaze-cas/src/plain/lazy_tests.rs:67,153,244`<br>`blaze-cas/src/plain/lent.rs:2107`<br>`blaze-cas/src/plain/lent_tests.rs:60,283,342,394,448,558,559,640`<br>`blaze-cas/src/plain/lock_wait_tests.rs:139,172,199`<br>`blaze-cas/src/plain/phase_commit_tests.rs:97,200,251,287,364,448,517,591,690,798,905,999,1140,1167,1194,1426,1453,1493,1554,1591,1640,1697,1746,1803,1843,1987,2030,2061,2082,2116,2180,2203,2235,2325,2615,2632,2666,2712,2751,2803,2899,3062,3205,3351,3521`<br>`blaze-cas/src/plain/pointer_tests.rs:94,214,232,270`<br>`blaze-cas/src/plain/reserved_tag_tests.rs:88,188`<br>`blaze-cas/src/plain/root_commit_tests.rs:98,116,134,159,213,276`<br>`blaze-cas/src/plain/segment_cap_recovery_tests.rs:561,923,1193,1269,1369,1572,1739,1902,2387,2404`<br>`blaze-cas/src/plain/segment_resurrect_tests.rs:359,545,786,1270,1555`<br>`blaze-cas/src/plain/sidecar_tests.rs:108,149,197,249,350,376,456,500,592,683,736,776`<br>`blaze-cas/src/plain/snapshot_tests.rs:324,458`<br>`blaze-cas/src/plain/tests.rs:1083,1225,1454,1516,1572,1634,1703,1736,1767,1800,1834,1968,2051,2077,2103,2127,2147,2198,2222,2272,2433,2487,3297,3604,3834,4110,4254,4436,4571,4824,4861,4938,4989,5039,5162,5229,5277,5345,5443,5495,5530,5567,5611,5657,5702,5769`<br>`blaze-cli-store-ops/src/code_store_tests.rs:138,186,256,296,374,646`<br>`blaze-session/src/build/lto.rs:2110`<br>`blaze-session/src/build/tests.rs:539,672,1889,2331,2684,2930,3014,3194,3450,3786`<br>`blaze-session/src/build/walk.rs:407`<br>`blaze-session/src/engine_body_record.rs:1033`<br>`blaze-session/src/engine_start.rs:3527,3571,3662,3752`<br>`blaze-session/src/own_process.rs:6055,7919,8066`<br>`blaze-session/src/reserve.rs:351,426,436`<br>`blaze-session/src/run_ids_tests.rs:2161`<br>`blaze-session/src/run_parent_tests.rs:2478`<br>`blaze-session/src/start_list_tests.rs:244`<br>`blaze-session/src/store/roots.rs:750,820,882,922,941,984`<br>`blaze-session/src/test_cache.rs:4431,4478,4703,4925,5076,5411,5689,5824,6001`<br>`blaze-session/src/tests/run_records_in_place_tests.rs:195,264,285,383` |
| `now` | `blaze-cas/src/plain/bottom_tests.rs:435,729`<br>`blaze-cas/src/plain/budget_tests.rs:92`<br>`blaze-cas/src/plain/cleanup_tests.rs:320,348,363,426`<br>`blaze-cas/src/plain/concurrent_compact_tests.rs:234,268`<br>`blaze-cas/src/plain/core.rs:2003,17506`<br>`blaze-cas/src/plain/driven.rs:661,671,704,1745,1778,1799,1800,2262,2325,2382,2397`<br>`blaze-cas/src/plain/enospc_gc_tests.rs:320`<br>`blaze-cas/src/plain/extent_tests.rs:449`<br>`blaze-cas/src/plain/index_tests.rs:141,180`<br>`blaze-cas/src/plain/lock_wait_tests.rs:68,142,144,146,154,161,174,181,204`<br>`blaze-cas/src/plain/phase_commit_tests.rs:62,1060,2548,3471,3588,3602`<br>`blaze-cas/src/plain/pointer_tests.rs:190`<br>`blaze-cas/src/plain/segment_cap_recovery_tests.rs:406,838`<br>`blaze-cas/src/plain/segment_resurrect_tests.rs:173,199`<br>`blaze-cas/src/plain/sidecar_tests.rs:814,877,996,1024`<br>`blaze-cas/src/plain/tests.rs:362,415,1470,1939,3627,5187` |
| `poll` | `blaze-cas/src/plain/bottom_tests.rs:414,711`<br>`blaze-cas/src/plain/budget_tests.rs:93`<br>`blaze-cas/src/plain/cleanup_tests.rs:320,348,363,426`<br>`blaze-cas/src/plain/concurrent_compact_tests.rs:235,269`<br>`blaze-cas/src/plain/core.rs:2004,4045,17507`<br>`blaze-cas/src/plain/driven.rs:670,1748,1801,2262,2325,2382,2397`<br>`blaze-cas/src/plain/enospc_gc_tests.rs:321`<br>`blaze-cas/src/plain/extent_tests.rs:428`<br>`blaze-cas/src/plain/index_tests.rs:141,180`<br>`blaze-cas/src/plain/lock_wait_tests.rs:68,146,204`<br>`blaze-cas/src/plain/phase_commit_tests.rs:63,1061,1126,1885,2549,3472,3589,3603`<br>`blaze-cas/src/plain/pointer_tests.rs:190`<br>`blaze-cas/src/plain/segment_cap_recovery_tests.rs:406,838`<br>`blaze-cas/src/plain/segment_resurrect_tests.rs:174,200`<br>`blaze-cas/src/plain/sidecar_tests.rs:815,878,997,1025`<br>`blaze-cas/src/plain/tests.rs:363,415,1470,1939,3627,5187` |
| `processes_died` | `blaze-cas/src/plain/arena_tests.rs:435,942`<br>`blaze-cas/src/plain/cleanup_tests.rs:650`<br>`blaze-cas/src/plain/concurrent_compact_tests.rs:526,862`<br>`blaze-cas/src/plain/phase_commit_tests.rs:208,742,2247`<br>`blaze-cas/src/plain/segment_cap_recovery_tests.rs:1084`<br>`blaze-cas/src/plain/segment_resurrect_tests.rs:974,979,1469`<br>`blaze-cas/src/plain/snapshot_tests.rs:310` |
| `release_lock` | `blaze-cas/src/plain/lock_wait_tests.rs:153,210` |
| `repair_syncs` | `blaze-cas/src/plain/phase_commit_tests.rs:3626` |
| `rot` | `blaze-cas/src/plain/extent_tests/recovery.rs:200`<br>`blaze-cas/src/plain/tests.rs:1563,1565,1665,1674,1675,1680,1684,1686,1778,1783,1920,2081,2106,4276` |
| `stamp` | `blaze-cas/src/plain/driven.rs:2214,2227` |
| `submit` | `blaze-cas/src/plain/bottom_tests.rs:406,703`<br>`blaze-cas/src/plain/budget_tests.rs:87`<br>`blaze-cas/src/plain/cleanup_tests.rs:307,359,425`<br>`blaze-cas/src/plain/concurrent_compact_tests.rs:226,260`<br>`blaze-cas/src/plain/core.rs:2002,4044,17500`<br>`blaze-cas/src/plain/driven.rs:665,1744,1798,2258,2321,2378,2393`<br>`blaze-cas/src/plain/enospc_gc_tests.rs:312`<br>`blaze-cas/src/plain/extent_tests.rs:416`<br>`blaze-cas/src/plain/index_tests.rs:134,179`<br>`blaze-cas/src/plain/lock_wait_tests.rs:64,145,203`<br>`blaze-cas/src/plain/phase_commit_tests.rs:57,1056,1125,1883,2499,3463`<br>`blaze-cas/src/plain/pointer_tests.rs:186`<br>`blaze-cas/src/plain/segment_cap_recovery_tests.rs:399,450,831`<br>`blaze-cas/src/plain/segment_resurrect_tests.rs:191,827,856,888,938,1365,1418,1610`<br>`blaze-cas/src/plain/sidecar_tests.rs:810,873,992,1020`<br>`blaze-cas/src/plain/tests.rs:357,411,1468,1936,3625,5183` |
| `waker` | — |
| `wall_ns` | `blaze-cas/src/plain/bottom_tests.rs:439,733`<br>`blaze-cas/src/plain/budget_tests.rs:94,127,202,228,387,396,414,466,652,1056,1209,1210,1216,1217,1372,1391,1392,1416,1432,1564,1596`<br>`blaze-cas/src/plain/cleanup_tests.rs:196,220,321,364,378`<br>`blaze-cas/src/plain/concurrent_compact_tests.rs:236,270,300,340`<br>`blaze-cas/src/plain/core.rs:2007,2065,2077,2103,2117,2129,2139,4042,4062,17508,17565,17589,17601,17632,17652,17682,17683,17712,17720,17738,17762,17777,17779,17783,17796,17806`<br>`blaze-cas/src/plain/driven.rs:676,743,810,853,888,1028,1049,1113,1127,1131,1188,1204,1279,1287,1338,2263,2277,2326,2383,2390,2398,2587,2593,2612`<br>`blaze-cas/src/plain/enospc_gc_tests.rs:179,214,322,468,484,523,716,744,774,821,1133,1148,1198,1324,1388`<br>`blaze-cas/src/plain/extent_tests.rs:453`<br>`blaze-cas/src/plain/extent_tests/recovery.rs:275,288,300,310`<br>`blaze-cas/src/plain/index_tests.rs:142,164,285`<br>`blaze-cas/src/plain/lent.rs:677,1437,1458`<br>`blaze-cas/src/plain/lent_tests.rs:456,462,489,501`<br>`blaze-cas/src/plain/lock_wait_tests.rs:69,93,147,205`<br>`blaze-cas/src/plain/phase_commit_tests.rs:64,109,421,461,487,554,616,944,956,1012,1022,1042,1062,1090,1128,1148,1153,1157,1173,1177,1183,1186,1204,1221,1241,1248,1253,1259,1262,1282,1285,1304,1306,1329,1370,1372,1389,1392,1398,1413,1435,1441,1460,1474,1476,1481,1500,1528,1535,1562,1564,1574,1606,1615,1651,1670,1678,1705,1709,1719,1722,1725,1729,1754,1763,1766,1775,1809,1815,1820,1828,1849,1910,1952,1969,1994,2037,2067,2088,2093,2134,2152,2417,2440,2550,2571,2590,2619,2636,2643,2650,2670,2678,2696,2697,2719,2726,2735,2758,2765,2782,2807,2815,2821,2908,2913,2920,2927,2940,2975,2978,2980,2981,2999,3015,3017,3018,3090,3126,3384,3473,3550,3590,3604,3659`<br>`blaze-cas/src/plain/pointer_tests.rs:176,191`<br>`blaze-cas/src/plain/segment_cap_recovery_tests.rs:407,642,839,882,1070,1141,1466,1519,1606,1808,1952,1955,2433,2455`<br>`blaze-cas/src/plain/segment_resurrect_tests.rs:175,201,238,270,321,879,1349`<br>`blaze-cas/src/plain/sidecar_tests.rs:741,744,816,879,998,1026`<br>`blaze-cas/src/plain/tests.rs:364,1115,1245,1464,1471,1523,1577,1578,1586,1710,1744,1789,1806,1822,1843,1869,1879,1908,1940,1987,2155,2210,2443,2472,2500,2507,3061,3238,3621,3628,4133,4839,4849,4870,5167,5177,5188` |

No-call methods deleted (including crate-private ones): `press`, `bytes_read`, `hold_sends`, `held_sends`, `hold_lists`, `lists_held`, `release_lists`, `fail_lists`, `slow_writes`, `stall_holders`, `hold_for`, `critical_section`, `allocated`, `bytes_copied`, `other_process`. The latter’s residual private machinery is not a public API; it is separate from the deleted method. `Prewarm`’s standalone native helper and its test were also deleted (only the effect called it).

## Functions generic over Driver

Inventory includes explicit `D: Driver` / `impl Driver` / `dyn Driver` parameters and methods of `impl<D: Driver>` (including `StoreD`), in the three requested crates. `pass-through` forwards a driver or merely threads a dependency; `store-calling` invokes the store seam; `direct-effect` constructs core effects. Test wrappers are marked in file names; driver implementations for test doubles are included when their generic signatures qualify. The source is `crate:file:line`.

| Crate:file:line | Function | Classification |
|---|---|---|
| `blaze-cas/src/plain/bottom.rs:117` | `new` | store-calling |
| `blaze-cas/src/plain/bottom.rs:123` | `submit` | pass-through |
| `blaze-cas/src/plain/bottom.rs:127` | `poll` | pass-through |
| `blaze-cas/src/plain/bottom.rs:131` | `in_flight` | pass-through |
| `blaze-cas/src/plain/bottom.rs:135` | `now` | pass-through |
| `blaze-cas/src/plain/bottom.rs:139` | `wall_ns` | pass-through |
| `blaze-cas/src/plain/bottom.rs:143` | `boot` | pass-through |
| `blaze-cas/src/plain/bottom.rs:147` | `waker` | pass-through |
| `blaze-cas/src/plain/bottom.rs:151` | `inline_files` | pass-through |
| `blaze-cas/src/plain/bottom.rs:159` | `into_inner` | pass-through |
| `blaze-cas/src/plain/bottom.rs:514` | `open` | store-calling |
| `blaze-cas/src/plain/bottom.rs:607` | `generation` | store-calling |
| `blaze-cas/src/plain/bottom.rs:612` | `started` | store-calling |
| `blaze-cas/src/plain/bottom.rs:618` | `high_water` | store-calling |
| `blaze-cas/src/plain/bottom.rs:622` | `inner` | store-calling |
| `blaze-cas/src/plain/bottom.rs:628` | `close` | direct-effect |
| `blaze-cas/src/plain/bottom.rs:639` | `make` | direct-effect |
| `blaze-cas/src/plain/bottom.rs:650` | `require_done` | store-calling |
| `blaze-cas/src/plain/bottom.rs:656` | `inner_error` | store-calling |
| `blaze-cas/src/plain/bottom.rs:668` | `own` | store-calling |
| `blaze-cas/src/plain/bottom.rs:697` | `tag` | store-calling |
| `blaze-cas/src/plain/bottom.rs:704` | `find` | store-calling |
| `blaze-cas/src/plain/bottom.rs:710` | `at` | store-calling |
| `blaze-cas/src/plain/bottom.rs:715` | `placed` | store-calling |
| `blaze-cas/src/plain/bottom.rs:719` | `add_dirs` | store-calling |
| `blaze-cas/src/plain/bottom.rs:727` | `drop_run` | store-calling |
| `blaze-cas/src/plain/bottom.rs:740` | `place` | store-calling |
| `blaze-cas/src/plain/bottom.rs:760` | `mark` | store-calling |
| `blaze-cas/src/plain/bottom.rs:775` | `alloc` | store-calling |
| `blaze-cas/src/plain/bottom.rs:820` | `free_runs` | store-calling |
| `blaze-cas/src/plain/bottom.rs:843` | `first_fit` | store-calling |
| `blaze-cas/src/plain/bottom.rs:851` | `snapshot_free` | store-calling |
| `blaze-cas/src/plain/bottom.rs:858` | `slot_at` | store-calling |
| `blaze-cas/src/plain/bottom.rs:863` | `encode` | store-calling |
| `blaze-cas/src/plain/bottom.rs:926` | `decode` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1000` | `names` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1032` | `is_busy` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1039` | `start` | direct-effect |
| `blaze-cas/src/plain/bottom.rs:1132` | `answer` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1137` | `inner_op` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1154` | `write_at` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1205` | `truncate` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1249` | `write_whole` | direct-effect |
| `blaze-cas/src/plain/bottom.rs:1265` | `move_file` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1299` | `rename` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1321` | `list` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1359` | `refuse` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1366` | `flip` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1387` | `start_flip` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1421` | `flip_step` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1471` | `set_stage` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1477` | `flip_sync` | direct-effect |
| `blaze-cas/src/plain/bottom.rs:1484` | `end_flip` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1504` | `landed` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1589` | `unpark` | store-calling |
| `blaze-cas/src/plain/bottom.rs:1602` | `submit` | pass-through |
| `blaze-cas/src/plain/bottom.rs:1610` | `poll` | pass-through |
| `blaze-cas/src/plain/bottom.rs:1634` | `in_flight` | pass-through |
| `blaze-cas/src/plain/bottom.rs:1638` | `now` | pass-through |
| `blaze-cas/src/plain/bottom.rs:1642` | `wall_ns` | pass-through |
| `blaze-cas/src/plain/bottom.rs:1646` | `boot` | pass-through |
| `blaze-cas/src/plain/bottom.rs:1650` | `waker` | pass-through |
| `blaze-cas/src/plain/bottom.rs:1656` | `inline_files` | pass-through |
| `blaze-cas/src/plain/bottom.rs:1664` | `into_inner` | pass-through |
| `blaze-cas/src/plain/driven.rs:505` | `driver_tags` | store-calling |
| `blaze-cas/src/plain/driven.rs:515` | `with` | store-calling |
| `blaze-cas/src/plain/driven.rs:520` | `with_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:527` | `exclude_from_backup` | store-calling |
| `blaze-cas/src/plain/driven.rs:533` | `planted` | store-calling |
| `blaze-cas/src/plain/driven.rs:541` | `cut` | store-calling |
| `blaze-cas/src/plain/driven.rs:548` | `disable_auto_merge` | store-calling |
| `blaze-cas/src/plain/driven.rs:552` | `bare` | store-calling |
| `blaze-cas/src/plain/driven.rs:571` | `with_core_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:578` | `opened_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:617` | `unroot_holed_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:642` | `acknowledge` | store-calling |
| `blaze-cas/src/plain/driven.rs:651` | `run` | store-calling |
| `blaze-cas/src/plain/driven.rs:655` | `run_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:659` | `run_with_par` | pass-through |
| `blaze-cas/src/plain/driven.rs:718` | `load_extent_directory` | direct-effect |
| `blaze-cas/src/plain/driven.rs:738` | `get_extent` | store-calling |
| `blaze-cas/src/plain/driven.rs:761` | `core` | store-calling |
| `blaze-cas/src/plain/driven.rs:765` | `core_mut` | store-calling |
| `blaze-cas/src/plain/driven.rs:769` | `driver` | store-calling |
| `blaze-cas/src/plain/driven.rs:774` | `into_driver` | store-calling |
| `blaze-cas/src/plain/driven.rs:778` | `report` | store-calling |
| `blaze-cas/src/plain/driven.rs:784` | `sidecar_corrupt` | store-calling |
| `blaze-cas/src/plain/driven.rs:793` | `get` | store-calling |
| `blaze-cas/src/plain/driven.rs:800` | `get_hinted` | store-calling |
| `blaze-cas/src/plain/driven.rs:804` | `get_hinted_for` | store-calling |
| `blaze-cas/src/plain/driven.rs:835` | `get_root` | store-calling |
| `blaze-cas/src/plain/driven.rs:848` | `newest` | store-calling |
| `blaze-cas/src/plain/driven.rs:866` | `got` | store-calling |
| `blaze-cas/src/plain/driven.rs:870` | `has` | store-calling |
| `blaze-cas/src/plain/driven.rs:878` | `map_all_for_maintenance` | store-calling |
| `blaze-cas/src/plain/driven.rs:883` | `map_all_par_for_maintenance` | store-calling |
| `blaze-cas/src/plain/driven.rs:903` | `hand_losses` | store-calling |
| `blaze-cas/src/plain/driven.rs:915` | `mapped_of_named` | store-calling |
| `blaze-cas/src/plain/driven.rs:920` | `probes` | store-calling |
| `blaze-cas/src/plain/driven.rs:926` | `scrub` | store-calling |
| `blaze-cas/src/plain/driven.rs:931` | `put` | store-calling |
| `blaze-cas/src/plain/driven.rs:935` | `root` | store-calling |
| `blaze-cas/src/plain/driven.rs:951` | `root_names_held` | store-calling |
| `blaze-cas/src/plain/driven.rs:977` | `root_for_owned` | store-calling |
| `blaze-cas/src/plain/driven.rs:983` | `root_through_owned` | store-calling |
| `blaze-cas/src/plain/driven.rs:991` | `root_through_union_owned` | store-calling |
| `blaze-cas/src/plain/driven.rs:1003` | `unroot` | store-calling |
| `blaze-cas/src/plain/driven.rs:1009` | `commit_with` | store-calling |
| `blaze-cas/src/plain/driven.rs:1015` | `commit_with_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:1023` | `map_for_commit_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:1039` | `map_for_commit_roots_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:1076` | `unsettled_root_maps` | store-calling |
| `blaze-cas/src/plain/driven.rs:1082` | `commit_records` | store-calling |
| `blaze-cas/src/plain/driven.rs:1088` | `commit_records_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:1093` | `stage_payloads_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:1097` | `commit_scoped_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:1146` | `compact` | store-calling |
| `blaze-cas/src/plain/driven.rs:1152` | `compact_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:1159` | `compact_foreground` | store-calling |
| `blaze-cas/src/plain/driven.rs:1165` | `compact_foreground_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:1186` | `fold_tiered_slice_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:1198` | `fold_tiered_slice` | store-calling |
| `blaze-cas/src/plain/driven.rs:1203` | `plan_gc` | store-calling |
| `blaze-cas/src/plain/driven.rs:1214` | `over_budget` | store-calling |
| `blaze-cas/src/plain/driven.rs:1219` | `total_bytes` | store-calling |
| `blaze-cas/src/plain/driven.rs:1224` | `cap_bytes` | store-calling |
| `blaze-cas/src/plain/driven.rs:1229` | `set_cap` | store-calling |
| `blaze-cas/src/plain/driven.rs:1234` | `set_temperature` | store-calling |
| `blaze-cas/src/plain/driven.rs:1241` | `fold_slice` | store-calling |
| `blaze-cas/src/plain/driven.rs:1252` | `take_sliced` | store-calling |
| `blaze-cas/src/plain/driven.rs:1257` | `root_for` | store-calling |
| `blaze-cas/src/plain/driven.rs:1262` | `index` | store-calling |
| `blaze-cas/src/plain/driven.rs:1267` | `root_through` | store-calling |
| `blaze-cas/src/plain/driven.rs:1272` | `hint_replaced_indexes` | store-calling |
| `blaze-cas/src/plain/driven.rs:1278` | `renew_root` | store-calling |
| `blaze-cas/src/plain/driven.rs:1286` | `rely_root` | store-calling |
| `blaze-cas/src/plain/driven.rs:1293` | `has_pending_roots` | store-calling |
| `blaze-cas/src/plain/driven.rs:1299` | `needs_housekeeping` | store-calling |
| `blaze-cas/src/plain/driven.rs:1306` | `needs_bg_gc` | store-calling |
| `blaze-cas/src/plain/driven.rs:1312` | `has_unmapped_or_unsealed_segments` | store-calling |
| `blaze-cas/src/plain/driven.rs:1317` | `index_beside` | store-calling |
| `blaze-cas/src/plain/driven.rs:1322` | `index_beside_presorted` | store-calling |
| `blaze-cas/src/plain/driven.rs:1327` | `index_beside_presorted_batch_par` | store-calling |
| `blaze-cas/src/plain/driven.rs:1332` | `release_lease` | store-calling |
| `blaze-cas/src/plain/driven.rs:1337` | `rearm_lease` | store-calling |
| `blaze-cas/src/plain/driven.rs:1343` | `set_commit_durability` | store-calling |
| `blaze-cas/src/plain/driven.rs:1348` | `set_pid` | store-calling |
| `blaze-cas/src/plain/driven.rs:1352` | `set_staged_owner_check` | store-calling |
| `blaze-cas/src/plain/driven.rs:1357` | `set_external_reader_since` | store-calling |
| `blaze-cas/src/plain/driven.rs:1362` | `set_session_pinned` | store-calling |
| `blaze-cas/src/plain/driven.rs:1367` | `direct_mmap_root` | store-calling |
| `blaze-cas/src/plain/driven.rs:1372` | `reclaim_dead_leases` | store-calling |
| `blaze-cas/src/plain/driven.rs:1379` | `head_identity_on_disk` | direct-effect |
| `blaze-cas/src/plain/driven.rs:1460` | `head_generation_on_disk` | store-calling |
| `blaze-cas/src/plain/driven.rs:1468` | `seal` | store-calling |
| `blaze-cas/src/plain/driven.rs:1475` | `seal_foreground` | store-calling |
| `blaze-cas/src/plain/driven.rs:1487` | `scrub_next` | store-calling |
| `blaze-cas/src/plain/driven.rs:1503` | `machine` | store-calling |
| `blaze-cas/src/plain/driven.rs:1511` | `machine_spelled` | store-calling |
| `blaze-cas/src/plain/driven.rs:1526` | `fetch_missing` | store-calling |
| `blaze-cas/src/plain/driven.rs:1589` | `pull` | store-calling |
| `blaze-cas/src/plain/driven.rs:1718` | `publish` | store-calling |
| `blaze-cas/src/plain/driven.rs:1738` | `try_acquire` | direct-effect |
| `blaze-cas/src/plain/driven.rs:1791` | `drop` | direct-effect |
| `blaze-cas/src/plain/driven/extent_write.rs:23` | `admit_extent` | store-calling |
| `blaze-cas/src/plain/driven/extent_write.rs:39` | `stage_borrowed` | store-calling |
| `blaze-cas/src/plain/driven/extent_write.rs:108` | `write_pair` | direct-effect |
| `blaze-cas/src/plain/driven/extent_write.rs:145` | `write_extent` | store-calling |
| `blaze-cas/src/plain/driven/extent_write.rs:160` | `finish_extent` | direct-effect |
| `blaze-cas/src/plain/driven/extent_write.rs:205` | `stage_extent` | direct-effect |
| `blaze-cas/src/plain/driven/extent_write.rs:238` | `check_record` | store-calling |
| `blaze-cas/src/plain/driven/extent_write.rs:271` | `abandon_extent` | direct-effect |
| `blaze-cas/src/plain/driven/extent_write.rs:297` | `extent_effect` | store-calling |
| `blaze-cas/src/plain/handle.rs:161` | `new` | store-calling |
| `blaze-cas/src/plain/handle.rs:190` | `into_writer` | store-calling |
| `blaze-cas/src/plain/handle.rs:196` | `refresh` | store-calling |
| `blaze-cas/src/plain/handle.rs:265` | `find` | store-calling |
| `blaze-cas/src/plain/handle.rs:278` | `find_pass` | store-calling |
| `blaze-cas/src/plain/handle.rs:308` | `lane` | store-calling |
| `blaze-cas/src/plain/handle.rs:325` | `thread_lane` | store-calling |
| `blaze-cas/src/plain/handle.rs:336` | `own_lane` | store-calling |
| `blaze-cas/src/plain/handle.rs:344` | `put_in` | store-calling |
| `blaze-cas/src/plain/handle.rs:407` | `lane_copy` | store-calling |
| `blaze-cas/src/plain/handle.rs:425` | `get` | store-calling |
| `blaze-cas/src/plain/handle.rs:443` | `commit_lanes` | store-calling |
| `blaze-cas/src/plain/handle.rs:511` | `writer` | store-calling |
| `blaze-cas/src/plain/handle.rs:558` | `read` | store-calling |
| `blaze-cas/src/plain/handle.rs:571` | `map` | store-calling |
| `blaze-cas/src/plain/handle.rs:603` | `put` | store-calling |
| `blaze-cas/src/plain/handle.rs:613` | `commit` | store-calling |
| `blaze-cas/src/plain/handle.rs:621` | `compact` | store-calling |
| `blaze-cas/src/plain/lent.rs:605` | `lend` | store-calling |
| `blaze-cas/src/plain/lent.rs:622` | `new` | store-calling |
| `blaze-cas/src/plain/lent.rs:627` | `with_visibility` | store-calling |
| `blaze-cas/src/plain/lent.rs:631` | `planted` | store-calling |
| `blaze-cas/src/plain/lent.rs:635` | `planted_in` | store-calling |
| `blaze-cas/src/plain/lent.rs:664` | `with_arena_caps` | store-calling |
| `blaze-cas/src/plain/lent.rs:670` | `visibility` | store-calling |
| `blaze-cas/src/plain/lent.rs:676` | `wall_ns` | pass-through |
| `blaze-cas/src/plain/lent.rs:682` | `admit_extent` | store-calling |
| `blaze-cas/src/plain/lent.rs:693` | `get_extent` | store-calling |
| `blaze-cas/src/plain/lent.rs:710` | `get_committed` | store-calling |
| `blaze-cas/src/plain/lent.rs:741` | `tag_of` | store-calling |
| `blaze-cas/src/plain/lent.rs:762` | `with_bytes` | store-calling |
| `blaze-cas/src/plain/lent.rs:787` | `kept_arenas` | store-calling |
| `blaze-cas/src/plain/lent.rs:792` | `shared_slabs` | store-calling |
| `blaze-cas/src/plain/lent.rs:800` | `get` | store-calling |
| `blaze-cas/src/plain/lent.rs:806` | `get_root` | store-calling |
| `blaze-cas/src/plain/lent.rs:818` | `get_hinted` | store-calling |
| `blaze-cas/src/plain/lent.rs:891` | `holds` | store-calling |
| `blaze-cas/src/plain/lent.rs:914` | `put` | store-calling |
| `blaze-cas/src/plain/lent.rs:921` | `put_parts` | store-calling |
| `blaze-cas/src/plain/lent.rs:928` | `refresh_parts` | store-calling |
| `blaze-cas/src/plain/lent.rs:932` | `stage_parts` | store-calling |
| `blaze-cas/src/plain/lent.rs:981` | `put_batch_with_crc` | store-calling |
| `blaze-cas/src/plain/lent.rs:1090` | `copy_in_with_crc` | store-calling |
| `blaze-cas/src/plain/lent.rs:1273` | `point` | store-calling |
| `blaze-cas/src/plain/lent.rs:1309` | `pointed` | store-calling |
| `blaze-cas/src/plain/lent.rs:1319` | `newest_target` | store-calling |
| `blaze-cas/src/plain/lent.rs:1348` | `alloc` | store-calling |
| `blaze-cas/src/plain/lent.rs:1353` | `uncommitted_bytes` | store-calling |
| `blaze-cas/src/plain/lent.rs:1359` | `root` | store-calling |
| `blaze-cas/src/plain/lent.rs:1364` | `roots` | store-calling |
| `blaze-cas/src/plain/lent.rs:1369` | `has_root` | store-calling |
| `blaze-cas/src/plain/lent.rs:1375` | `has_pending_roots` | store-calling |
| `blaze-cas/src/plain/lent.rs:1383` | `commit` | store-calling |
| `blaze-cas/src/plain/lent.rs:1389` | `commit_par` | store-calling |
| `blaze-cas/src/plain/lent.rs:1395` | `flush_payloads_par` | store-calling |
| `blaze-cas/src/plain/lent.rs:1401` | `stage_payloads_par` | store-calling |
| `blaze-cas/src/plain/lent.rs:1406` | `staged_segments_len` | store-calling |
| `blaze-cas/src/plain/lent.rs:1411` | `staged_bytes` | store-calling |
| `blaze-cas/src/plain/lent.rs:1415` | `commit_scoped_par` | store-calling |
| `blaze-cas/src/plain/lent.rs:1537` | `commit_pending_par` | store-calling |
| `blaze-cas/src/plain/lent.rs:1579` | `seal_run` | store-calling |
| `blaze-cas/src/plain/lent.rs:1634` | `map_all_for_maintenance` | store-calling |
| `blaze-cas/src/plain/lent.rs:1639` | `set_temperature` | store-calling |
| `blaze-cas/src/plain/lent.rs:1644` | `map_all_par_for_maintenance` | store-calling |
| `blaze-cas/src/plain/lent.rs:1649` | `seal` | store-calling |
| `blaze-cas/src/plain/lent.rs:1654` | `seal_foreground` | store-calling |
| `blaze-cas/src/plain/lent.rs:1659` | `compact` | store-calling |
| `blaze-cas/src/plain/lent.rs:1665` | `compact_par` | store-calling |
| `blaze-cas/src/plain/lent.rs:1670` | `compact_foreground` | store-calling |
| `blaze-cas/src/plain/lent.rs:1676` | `compact_foreground_par` | store-calling |
| `blaze-cas/src/plain/lent.rs:1682` | `fold_slice` | store-calling |
| `blaze-cas/src/plain/lent.rs:1687` | `take_sliced` | store-calling |
| `blaze-cas/src/plain/lent.rs:1696` | `clean_on` | store-calling |
| `blaze-cas/src/plain/lent.rs:1701` | `clean_on_par` | store-calling |
| `blaze-cas/src/plain/lent.rs:1718` | `root_for` | store-calling |
| `blaze-cas/src/plain/lent.rs:1728` | `index` | store-calling |
| `blaze-cas/src/plain/lent.rs:1734` | `root_through` | store-calling |
| `blaze-cas/src/plain/lent.rs:1742` | `root_through_union` | store-calling |
| `blaze-cas/src/plain/lent.rs:1751` | `hint_replaced_indexes` | store-calling |
| `blaze-cas/src/plain/lent.rs:1756` | `index_beside` | store-calling |
| `blaze-cas/src/plain/lent.rs:1761` | `index_beside_presorted` | store-calling |
| `blaze-cas/src/plain/lent.rs:1770` | `index_beside_presorted_batch_par` | store-calling |
| `blaze-cas/src/plain/lent.rs:1780` | `roots_expiring` | store-calling |
| `blaze-cas/src/plain/lent.rs:1786` | `leases` | store-calling |
| `blaze-cas/src/plain/lent.rs:1791` | `leases_len` | store-calling |
| `blaze-cas/src/plain/lent.rs:1796` | `set_commit_durability` | store-calling |
| `blaze-cas/src/plain/lent.rs:1801` | `set_pid` | store-calling |
| `blaze-cas/src/plain/lent.rs:1806` | `set_staged_owner_check` | store-calling |
| `blaze-cas/src/plain/lent.rs:1811` | `set_external_reader_since` | store-calling |
| `blaze-cas/src/plain/lent.rs:1816` | `set_session_pinned` | store-calling |
| `blaze-cas/src/plain/lent.rs:1822` | `reclaim_dead_leases` | store-calling |
| `blaze-cas/src/plain/lent.rs:1828` | `needs_commit` | store-calling |
| `blaze-cas/src/plain/lent.rs:1834` | `needs_seal` | store-calling |
| `blaze-cas/src/plain/lent.rs:1840` | `has_unmapped_or_unsealed_segments` | store-calling |
| `blaze-cas/src/plain/lent.rs:1845` | `carried` | store-calling |
| `blaze-cas/src/plain/lent.rs:1850` | `root_named` | store-calling |
| `blaze-cas/src/plain/lent.rs:1856` | `renew_root` | store-calling |
| `blaze-cas/src/plain/lent.rs:1863` | `rely_root` | store-calling |
| `blaze-cas/src/plain/lent.rs:1869` | `needs_housekeeping` | store-calling |
| `blaze-cas/src/plain/lent.rs:1874` | `plan_gc` | store-calling |
| `blaze-cas/src/plain/lent.rs:1879` | `over_budget` | store-calling |
| `blaze-cas/src/plain/lent.rs:1884` | `total_bytes` | store-calling |
| `blaze-cas/src/plain/lent.rs:1889` | `cap_bytes` | store-calling |
| `blaze-cas/src/plain/lent.rs:1894` | `set_cap` | store-calling |
| `blaze-cas/src/plain/lent.rs:1899` | `named` | store-calling |
| `blaze-cas/src/plain/lent.rs:1905` | `release_lease` | store-calling |
| `blaze-cas/src/plain/lent.rs:1910` | `unroot` | store-calling |
| `blaze-cas/src/plain/lent.rs:1917` | `rearm_lease` | store-calling |
| `blaze-cas/src/plain/lent.rs:1922` | `generation` | store-calling |
| `blaze-cas/src/plain/lent.rs:1928` | `head_identity_on_disk` | store-calling |
| `blaze-cas/src/plain/lent.rs:1934` | `head_generation_on_disk` | store-calling |
| `blaze-cas/src/plain/lent.rs:1942` | `reclaim_between_requests` | store-calling |
| `blaze-cas/src/plain/lent.rs:2027` | `machine` | store-calling |
| `blaze-cas/src/plain/lent.rs:2034` | `machine_spelled` | store-calling |
| `blaze-cas/src/plain/lent.rs:2039` | `mapped_of_named` | store-calling |
| `blaze-cas/src/plain/lent.rs:2045` | `named_most` | store-calling |
| `blaze-cas/src/plain/lent.rs:2050` | `probes` | store-calling |
| `blaze-cas/src/plain/lent.rs:2054` | `counts` | store-calling |
| `blaze-cas/src/plain/lent.rs:2061` | `put_tally` | store-calling |
| `blaze-cas/src/plain/lent.rs:2068` | `report_with` | store-calling |
| `blaze-cas/src/plain/lent.rs:2075` | `store_with` | store-calling |
| `blaze-cas/src/plain/lent.rs:2081` | `cut` | store-calling |
| `blaze-cas/src/plain/lent.rs:2086` | `into_store` | store-calling |
| `blaze-cas/src/plain/snapshot.rs:865` | `snapshot_in` | store-calling |
| `blaze-cas/src/plain/snapshot.rs:873` | `open_lazy_snapshot_in` | store-calling |
| `blaze-cas/src/plain/snapshot.rs:887` | `snapshot_planted` | store-calling |
| `blaze-cli-store-ops/src/code_store.rs:225` | `pinned_record` | pass-through |
| `blaze-cli-store-ops/src/code_store.rs:233` | `new` | store-calling |
| `blaze-cli-store-ops/src/code_store.rs:252` | `with_flight_home` | pass-through |
| `blaze-cli-store-ops/src/code_store.rs:262` | `flight_root` | pass-through |
| `blaze-cli-store-ops/src/code_store.rs:266` | `pin_committed` | store-calling |
| `blaze-cli-store-ops/src/code_store.rs:290` | `commit_and_pin` | store-calling |
| `blaze-cli-store-ops/src/code_store.rs:295` | `pin_pending` | store-calling |
| `blaze-cli-store-ops/src/code_store.rs:307` | `commit_and_pin_if_needed` | store-calling |
| `blaze-cli-store-ops/src/code_store.rs:320` | `disable_lir_pinning_for_test` | pass-through |
| `blaze-cli-store-ops/src/code_store.rs:325` | `has_activity` | pass-through |
| `blaze-cli-store-ops/src/code_store.rs:344` | `ensure_persisted` | store-calling |
| `blaze-cli-store-ops/src/code_store.rs:414` | `toolchain_made` | pass-through |
| `blaze-cli-store-ops/src/code_store.rs:423` | `wrote` | pass-through |
| `blaze-cli-store-ops/src/code_store.rs:434` | `reached` | pass-through |
| `blaze-cli-store-ops/src/code_store.rs:444` | `reach` | pass-through |
| `blaze-cli-store-ops/src/code_store.rs:457` | `put_lir_payload` | store-calling |
| `blaze-cli-store-ops/src/code_store.rs:491` | `has_and_reach_code` | store-calling |
| `blaze-cli-store-ops/src/code_store.rs:529` | `get` | store-calling |
| `blaze-cli-store-ops/src/code_store.rs:548` | `read_entry` | pass-through |
| `blaze-cli-store-ops/src/code_store.rs:559` | `put` | store-calling |
| `blaze-cli-store-ops/src/code_store.rs:579` | `pointed` | store-calling |
| `blaze-cli-store-ops/src/code_store.rs:604` | `point` | store-calling |
| `blaze-cli-store-ops/src/code_store_tests.rs:51` | `open` | pass-through |
| `blaze-cli-store-ops/src/code_store_tests.rs:76` | `finish` | store-calling |
| `blaze-session/src/boot_image.rs:2188` | `local_image` | store-calling |
| `blaze-session/src/boot_image.rs:2213` | `probe_cas` | store-calling |
| `blaze-session/src/boot_image.rs:2231` | `load_cas` | store-calling |
| `blaze-session/src/boot_image.rs:2241` | `load_extent` | store-calling |
| `blaze-session/src/boot_image.rs:2258` | `save_cas` | store-calling |
| `blaze-session/src/boot_image.rs:2270` | `save_record` | store-calling |
| `blaze-session/src/boot_image.rs:2307` | `save_bin_frontier` | store-calling |
| `blaze-session/src/boot_image.rs:2328` | `load_bin_frontier` | store-calling |
| `blaze-session/src/boot_image.rs:2362` | `load_warm_image` | store-calling |
| `blaze-session/src/boot_image.rs:2383` | `save_warm_image` | store-calling |
| `blaze-session/src/boot_image.rs:2475` | `find_and_materialize` | store-calling |
| `blaze-session/src/build/assemble.rs:760` | `emit_tls_specials_into_codes` | pass-through |
| `blaze-session/src/build/assemble.rs:788` | `emit_tls_specials_if_row_present` | pass-through |
| `blaze-session/src/build/assemble.rs:1403` | `assemble_export_rows` | store-calling |
| `blaze-session/src/build/bundle.rs:132` | `boot_image` | pass-through |
| `blaze-session/src/build/jit.rs:397` | `commit_boot_only` | store-calling |
| `blaze-session/src/build/lto.rs:1127` | `new` | store-calling |
| `blaze-session/src/build/lto.rs:1182` | `take_error` | pass-through |
| `blaze-session/src/build/lto.rs:1194` | `format_lent` | store-calling |
| `blaze-session/src/build/lto.rs:1202` | `keep_fault` | pass-through |
| `blaze-session/src/build/lto.rs:1209` | `into_touched_keys` | pass-through |
| `blaze-session/src/build/lto.rs:1215` | `record_touched` | pass-through |
| `blaze-session/src/build/lto.rs:1225` | `lir_key` | pass-through |
| `blaze-session/src/build/lto.rs:1255` | `unkeyed_lir` | pass-through |
| `blaze-session/src/build/lto.rs:1270` | `producer_digest` | pass-through |
| `blaze-session/src/build/lto.rs:1274` | `sync_reader` | pass-through |
| `blaze-session/src/build/lto.rs:1281` | `get` | pass-through |
| `blaze-session/src/build/lto.rs:1296` | `get_slice_with` | pass-through |
| `blaze-session/src/build/lto.rs:1327` | `put` | pass-through |
| `blaze-session/src/build/lto.rs:1331` | `put_with_class` | pass-through |
| `blaze-session/src/build/lto.rs:1335` | `put_batch` | store-calling |
| `blaze-session/src/build/lto.rs:1399` | `touch_with_class` | pass-through |
| `blaze-session/src/build/lto.rs:1403` | `progress_sink` | pass-through |
| `blaze-session/src/build/lto.rs:1407` | `now_ns` | pass-through |
| `blaze-session/src/build/lto.rs:1481` | `persist_public_toolchain_opt_record` | store-calling |
| `blaze-session/src/build/lto.rs:1589` | `run_export_lto_phase` | store-calling |
| `blaze-session/src/build/mod.rs:641` | `run_walk_and_completeness` | pass-through |
| `blaze-session/src/build/walk.rs:786` | `into_flusher` | pass-through |
| `blaze-session/src/build/walk.rs:792` | `drop` | store-calling |
| `blaze-session/src/build/walk.rs:802` | `instance_flusher` | pass-through |
| `blaze-session/src/build/walk.rs:858` | `write` | store-calling |
| `blaze-session/src/build/walk.rs:884` | `sync` | pass-through |
| `blaze-session/src/build/walk.rs:948` | `flush_instances` | pass-through |
| `blaze-session/src/build/walk.rs:964` | `record_staged_puts` | pass-through |
| `blaze-session/src/build/walk.rs:974` | `flush_staged_puts` | pass-through |
| `blaze-session/src/build/walk.rs:988` | `total_rows` | pass-through |
| `blaze-session/src/build/walk.rs:992` | `done_rows` | pass-through |
| `blaze-session/src/build/walk.rs:1001` | `run_serial_row` | pass-through |
| `blaze-session/src/build/walk.rs:1291` | `begin_row` | pass-through |
| `blaze-session/src/build/walk.rs:1369` | `finish_row` | pass-through |
| `blaze-session/src/build/walk.rs:1380` | `format_row_label` | pass-through |
| `blaze-session/src/build/walk.rs:1386` | `infra_error` | pass-through |
| `blaze-session/src/build/walk.rs:1395` | `cancelled` | pass-through |
| `blaze-session/src/build/walk.rs:1401` | `early_code` | pass-through |
| `blaze-session/src/build/walk.rs:1462` | `drain_ready` | pass-through |
| `blaze-session/src/build/walk.rs:1474` | `prepare_row` | pass-through |
| `blaze-session/src/build/walk.rs:1803` | `accept_row` | pass-through |
| `blaze-session/src/build/walk.rs:2191` | `walk_remaining_parallel` | store-calling |
| `blaze-session/src/build/walk.rs:2527` | `run_export_walk_phase` | pass-through |
| `blaze-session/src/build/walk.rs:2541` | `stage_export_walk` | pass-through |
| `blaze-session/src/build/walk.rs:2949` | `publish_export_walk` | pass-through |
| `blaze-session/src/build/walk_cache.rs:112` | `keep_export_roots` | store-calling |
| `blaze-session/src/build/walk_cache.rs:139` | `flush_worker_typed_batches` | store-calling |
| `blaze-session/src/build/walk_cache.rs:201` | `flush_dep_body_ir_puts` | store-calling |
| `blaze-session/src/build/walk_cache.rs:274` | `checkpoint_export_roots` | store-calling |
| `blaze-session/src/build/walk_cache.rs:449` | `new` | pass-through |
| `blaze-session/src/build/walk_cache.rs:468` | `stage_lir` | pass-through |
| `blaze-session/src/build/walk_cache.rs:473` | `resolved_lir_key` | pass-through |
| `blaze-session/src/build/walk_cache.rs:478` | `plant_stub_before_lir_for_test` | pass-through |
| `blaze-session/src/build/walk_cache.rs:486` | `read_entry` | pass-through |
| `blaze-session/src/build/walk_cache.rs:495` | `get` | pass-through |
| `blaze-session/src/build/walk_cache.rs:508` | `put` | pass-through |
| `blaze-session/src/build/walk_cache.rs:553` | `pointed` | pass-through |
| `blaze-session/src/build/walk_cache.rs:574` | `point` | pass-through |
| `blaze-session/src/build/walk_cache.rs:590` | `found_outcome` | pass-through |
| `blaze-session/src/build/walk_cache.rs:834` | `load_one_walk_edge_cache` | store-calling |
| `blaze-session/src/build/walk_cache.rs:895` | `save_one_walk_edge_cache` | store-calling |
| `blaze-session/src/build/walk_cache.rs:976` | `load_in` | store-calling |
| `blaze-session/src/build/walk_cache.rs:1097` | `save_into` | store-calling |
| `blaze-session/src/build/walk_cache.rs:1455` | `step_row_serial_with_edges` | pass-through |
| `blaze-session/src/build/walk_cache.rs:1613` | `record_and_maybe_flush` | pass-through |
| `blaze-session/src/build/walk_cache.rs:1629` | `flush` | pass-through |
| `blaze-session/src/engine_answer.rs:220` | `unroot_checkout` | store-calling |
| `blaze-session/src/engine_answer.rs:923` | `open_root` | store-calling |
| `blaze-session/src/engine_answer.rs:1650` | `verify_dirty_scope_records` | store-calling |
| `blaze-session/src/engine_answer.rs:1788` | `load_answer` | store-calling |
| `blaze-session/src/engine_answer.rs:1817` | `open_root_from_lent` | store-calling |
| `blaze-session/src/engine_answer.rs:1848` | `load_pointer_from_lent` | store-calling |
| `blaze-session/src/engine_answer.rs:1865` | `load_pointer` | store-calling |
| `blaze-session/src/engine_answer.rs:1874` | `pointer_at` | store-calling |
| `blaze-session/src/engine_answer.rs:1916` | `load_lines` | store-calling |
| `blaze-session/src/engine_answer.rs:2094` | `carried_beside_indexes` | store-calling |
| `blaze-session/src/engine_answer.rs:2125` | `extend_beside_indexes` | store-calling |
| `blaze-session/src/engine_answer.rs:2278` | `save_edit` | store-calling |
| `blaze-session/src/engine_answer.rs:2300` | `save_edit_rekeying_all` | store-calling |
| `blaze-session/src/engine_answer.rs:2324` | `save_changes` | store-calling |
| `blaze-session/src/engine_answer.rs:2368` | `save_for_check` | store-calling |
| `blaze-session/src/engine_answer.rs:2445` | `put_local_answer_one` | store-calling |
| `blaze-session/src/engine_answer.rs:2481` | `verify` | store-calling |
| `blaze-session/src/engine_answer.rs:2520` | `verify_encoded_records` | store-calling |
| `blaze-session/src/engine_answer.rs:2541` | `publish_page_reach_par` | store-calling |
| `blaze-session/src/engine_answer.rs:2717` | `save` | store-calling |
| `blaze-session/src/engine_answer.rs:3227` | `unroot_base_slot` | store-calling |
| `blaze-session/src/engine_answer.rs:3255` | `renew_base_slot` | store-calling |
| `blaze-session/src/engine_answer.rs:3290` | `kept_index_for_base` | store-calling |
| `blaze-session/src/engine_answer.rs:3309` | `keep_base` | store-calling |
| `blaze-session/src/engine_answer.rs:3423` | `read_single_key` | store-calling |
| `blaze-session/src/engine_answer.rs:3431` | `read_base_aux` | store-calling |
| `blaze-session/src/engine_answer.rs:3457` | `adopt_certified` | store-calling |
| `blaze-session/src/engine_answer.rs:3598` | `read_bases` | store-calling |
| `blaze-session/src/engine_answer.rs:3638` | `reach_roots_live_without_root` | store-calling |
| `blaze-session/src/engine_answer.rs:3679` | `verify_reach_roots` | store-calling |
| `blaze-session/src/engine_answer.rs:3779` | `open_named_base` | store-calling |
| `blaze-session/src/engine_answer.rs:3823` | `open_base_for_tools` | store-calling |
| `blaze-session/src/engine_answer.rs:3890` | `open_toolchain_base` | store-calling |
| `blaze-session/src/engine_answer.rs:3943` | `load_toolchain_base` | store-calling |
| `blaze-session/src/engine_answer.rs:3972` | `toolchain_rows` | store-calling |
| `blaze-session/src/engine_answer.rs:4002` | `publish_deferred_toolchain_base` | store-calling |
| `blaze-session/src/engine_answer.rs:4017` | `keep_toolchain_base` | store-calling |
| `blaze-session/src/engine_answer.rs:4380` | `held_root_bytes` | store-calling |
| `blaze-session/src/engine_answer.rs:4401` | `decode_lent_radix_shard` | store-calling |
| `blaze-session/src/engine_answer.rs:4413` | `read_lent_radix_shard` | store-calling |
| `blaze-session/src/engine_answer.rs:4430` | `test_pages_digest` | store-calling |
| `blaze-session/src/engine_answer.rs:4461` | `prove_last_reach_root` | store-calling |
| `blaze-session/src/engine_answer.rs:4514` | `prove_last_reach` | store-calling |
| `blaze-session/src/engine_answer.rs:4588` | `page_indexes` | store-calling |
| `blaze-session/src/engine_answer.rs:4663` | `root_through_reach` | store-calling |
| `blaze-session/src/engine_answer.rs:4717` | `publish_reach_shards_from` | store-calling |
| `blaze-session/src/engine_answer.rs:4883` | `unroot_reach_shards` | store-calling |
| `blaze-session/src/engine_answer.rs:4907` | `publish_reach_shards` | store-calling |
| `blaze-session/src/engine_answer.rs:4922` | `push_reach_shards` | store-calling |
| `blaze-session/src/engine_answer_rows.rs:138` | `verify_scope_record_owned` | store-calling |
| `blaze-session/src/engine_answer_rows.rs:166` | `verify_page_record` | store-calling |
| `blaze-session/src/engine_body_record.rs:274` | `put_dep_typed_if_absent_ns` | store-calling |
| `blaze-session/src/engine_body_record.rs:297` | `put_dep_typed_if_absent` | store-calling |
| `blaze-session/src/engine_check.rs:2073` | `filter_whole_lines_for_scope` | store-calling |
| `blaze-session/src/engine_check.rs:3127` | `seed_pinned_dep_probes` | store-calling |
| `blaze-session/src/engine_check.rs:3732` | `all_member_packages_from_graph` | store-calling |
| `blaze-session/src/engine_check.rs:5878` | `open_fallback_base` | store-calling |
| `blaze-session/src/engine_check.rs:9326` | `certified` | store-calling |
| `blaze-session/src/engine_check.rs:17068` | `run_check_opts` | pass-through |
| `blaze-session/src/engine_check.rs:17078` | `run_check_in` | pass-through |
| `blaze-session/src/engine_check.rs:17089` | `run_check_with_workers` | pass-through |
| `blaze-session/src/engine_check.rs:17101` | `run_check_mode` | pass-through |
| `blaze-session/src/engine_check/global.rs:527` | `probe` | store-calling |
| `blaze-session/src/engine_check/global.rs:713` | `commit` | store-calling |
| `blaze-session/src/engine_check/global.rs:785` | `directory_root` | store-calling |
| `blaze-session/src/engine_check/global.rs:795` | `read_directory` | store-calling |
| `blaze-session/src/engine_check/global.rs:804` | `publish` | store-calling |
| `blaze-session/src/engine_check/global.rs:817` | `record` | store-calling |
| `blaze-session/src/engine_lines.rs:2382` | `standing` | store-calling |
| `blaze-session/src/engine_lines.rs:2398` | `new_view` | store-calling |
| `blaze-session/src/engine_lines.rs:2415` | `render` | store-calling |
| `blaze-session/src/engine_lines.rs:2454` | `try_replay_standing` | store-calling |
| `blaze-session/src/engine_lines.rs:2571` | `publish` | store-calling |
| `blaze-session/src/engine_ready_edit.rs:592` | `decide_ready` | pass-through |
| `blaze-session/src/engine_script_reads.rs:1132` | `read_coverage` | store-calling |
| `blaze-session/src/engine_script_reads.rs:1201` | `pin_coverage` | store-calling |
| `blaze-session/src/engine_script_reads.rs:1251` | `prepare` | store-calling |
| `blaze-session/src/engine_script_reads.rs:1287` | `keep` | store-calling |
| `blaze-session/src/engine_seeds.rs:963` | `paged` | store-calling |
| `blaze-session/src/engine_seeds.rs:990` | `build` | store-calling |
| `blaze-session/src/engine_seeds.rs:1027` | `of` | store-calling |
| `blaze-session/src/engine_seeds.rs:1316` | `mount` | store-calling |
| `blaze-session/src/engine_seeds.rs:1370` | `merge` | store-calling |
| `blaze-session/src/engine_start.rs:790` | `held_record` | store-calling |
| `blaze-session/src/engine_start.rs:804` | `pointed_record` | store-calling |
| `blaze-session/src/engine_start.rs:820` | `point_record` | store-calling |
| `blaze-session/src/engine_start.rs:842` | `save_last_body_ids_if_moved` | store-calling |
| `blaze-session/src/engine_start.rs:855` | `load_last_body_ids` | store-calling |
| `blaze-session/src/engine_start.rs:1426` | `save_anchors` | store-calling |
| `blaze-session/src/engine_start.rs:1743` | `load_native_image_memo` | store-calling |
| `blaze-session/src/engine_start.rs:1807` | `save_native_image_memo` | store-calling |
| `blaze-session/src/engine_start.rs:1867` | `script_c_kind` | store-calling |
| `blaze-session/src/engine_start.rs:2853` | `load_test_inventory_cache` | store-calling |
| `blaze-session/src/engine_start.rs:2863` | `save_test_inventory_cache` | store-calling |
| `blaze-session/src/engine_store.rs:194` | `put_all` | store-calling |
| `blaze-session/src/own_process.rs:431` | `load_sota_scan_epoch` | store-calling |
| `blaze-session/src/own_process.rs:458` | `save_sota_scan_epoch` | store-calling |
| `blaze-session/src/own_process.rs:473` | `finish_sota_scan_epoch` | store-calling |
| `blaze-session/src/own_process.rs:506` | `publish_sota_writes` | store-calling |
| `blaze-session/src/own_process.rs:532` | `retain_datum_entries` | store-calling |
| `blaze-session/src/own_process.rs:549` | `root_worker_put` | store-calling |
| `blaze-session/src/own_process.rs:577` | `load_warm_launch_meta` | store-calling |
| `blaze-session/src/own_process.rs:598` | `save_warm_launch_meta` | store-calling |
| `blaze-session/src/own_process.rs:651` | `load` | store-calling |
| `blaze-session/src/own_process.rs:668` | `save` | store-calling |
| `blaze-session/src/own_process.rs:704` | `load` | store-calling |
| `blaze-session/src/own_process.rs:728` | `save` | store-calling |
| `blaze-session/src/own_process.rs:755` | `slot_index_keys` | store-calling |
| `blaze-session/src/own_process.rs:767` | `slot_index` | store-calling |
| `blaze-session/src/own_process.rs:784` | `persist_slot_index` | store-calling |
| `blaze-session/src/own_process.rs:881` | `retain_warm_delta` | store-calling |
| `blaze-session/src/own_process.rs:960` | `probe_direct_mmap_for_start` | store-calling |
| `blaze-session/src/own_process.rs:2617` | `new` | store-calling |
| `blaze-session/src/own_process.rs:2644` | `cached_opt` | pass-through |
| `blaze-session/src/own_process.rs:2672` | `blzlir_key` | pass-through |
| `blaze-session/src/own_process.rs:2676` | `producer` | pass-through |
| `blaze-session/src/own_process.rs:2680` | `is_opt_served_on_first_need` | pass-through |
| `blaze-session/src/own_process.rs:2684` | `loaded_opt_count` | pass-through |
| `blaze-session/src/own_process.rs:2688` | `collect_loaded_opt_keys` | pass-through |
| `blaze-session/src/own_process.rs:2702` | `collect_captured_blzlir_keys` | pass-through |
| `blaze-session/src/own_process.rs:2708` | `defer_error` | pass-through |
| `blaze-session/src/own_process.rs:2716` | `persist_blzlir_bytes` | store-calling |
| `blaze-session/src/own_process.rs:2738` | `for_verified_publication` | pass-through |
| `blaze-session/src/own_process.rs:2745` | `for_publication` | pass-through |
| `blaze-session/src/own_process.rs:2755` | `start` | pass-through |
| `blaze-session/src/own_process.rs:2759` | `ids` | pass-through |
| `blaze-session/src/own_process.rs:2763` | `maker` | pass-through |
| `blaze-session/src/own_process.rs:2767` | `form` | pass-through |
| `blaze-session/src/own_process.rs:2771` | `record_of` | pass-through |
| `blaze-session/src/own_process.rs:2775` | `statics_named` | pass-through |
| `blaze-session/src/own_process.rs:2779` | `each_vtable` | pass-through |
| `blaze-session/src/own_process.rs:2783` | `path_of` | pass-through |
| `blaze-session/src/own_process.rs:2787` | `named` | pass-through |
| `blaze-session/src/own_process.rs:2791` | `site_shown` | pass-through |
| `blaze-session/src/own_process.rs:2795` | `watch` | pass-through |
| `blaze-session/src/own_process.rs:2799` | `set_local_enclosers` | pass-through |
| `blaze-session/src/own_process.rs:2803` | `record_made` | pass-through |
| `blaze-session/src/own_process.rs:2820` | `record_verified` | pass-through |
| `blaze-session/src/own_process.rs:2833` | `deferred_verify_parts` | pass-through |
| `blaze-session/src/own_process.rs:2840` | `verified_closed_contents` | pass-through |
| `blaze-session/src/own_process.rs:2844` | `take_verified` | pass-through |
| `blaze-session/src/own_process.rs:2848` | `opt_record_for` | pass-through |
| `blaze-session/src/own_process.rs:2869` | `opt_rejected_target` | pass-through |
| `blaze-session/src/own_process.rs:2873` | `opt_selected` | pass-through |
| `blaze-session/src/own_process.rs:2877` | `read_opt_record` | pass-through |
| `blaze-session/src/own_process.rs:2887` | `item_text_bytes` | pass-through |
| `blaze-session/src/own_process.rs:2891` | `clock` | pass-through |
| `blaze-session/src/own_process.rs:2895` | `top_compile_alloc` | pass-through |
| `blaze-session/src/own_process.rs:2899` | `maker_stats` | pass-through |
| `blaze-session/src/own_process.rs:2903` | `take_last_make` | pass-through |
| `blaze-session/src/own_process.rs:2907` | `persist_captured_lir` | pass-through |
| `blaze-session/src/own_process.rs:2919` | `resolve_opt_values_in` | pass-through |
| `blaze-session/src/own_process.rs:3943` | `check` | pass-through |
| `blaze-session/src/own_process.rs:3981` | `resolve` | pass-through |
| `blaze-session/src/own_process.rs:4092` | `compile_osr_ready_payload` | store-calling |
| `blaze-session/src/own_process.rs:4451` | `persist_tier_up` | pass-through |
| `blaze-session/src/own_process.rs:4519` | `prepare_tier_up_dispatch` | store-calling |
| `blaze-session/src/own_process.rs:4576` | `request_tier_up` | pass-through |
| `blaze-session/src/own_process.rs:7079` | `shared_front` | pass-through |
| `blaze-session/src/own_process.rs:7082` | `serve_procs` | pass-through |
| `blaze-session/src/own_process.rs:7083` | `dispatch_compile` | pass-through |
| `blaze-session/src/own_process.rs:7097` | `try_recv_compile` | pass-through |
| `blaze-session/src/own_process.rs:7128` | `dispatch_tier_up` | pass-through |
| `blaze-session/src/own_process.rs:7136` | `try_recv_tier_up` | pass-through |
| `blaze-session/src/own_process.rs:7298` | `serve_procs` | pass-through |
| `blaze-session/src/own_process.rs:7301` | `dispatch_compile` | pass-through |
| `blaze-session/src/own_process.rs:7309` | `try_recv_compile` | pass-through |
| `blaze-session/src/own_process.rs:7312` | `dispatch_tier_up` | pass-through |
| `blaze-session/src/own_process.rs:7321` | `try_recv_tier_up` | pass-through |
| `blaze-session/src/own_process/cache.rs:52` | `load_blzlir_by_base_key` | store-calling |
| `blaze-session/src/own_process/cache.rs:65` | `cached_lir_bytes` | store-calling |
| `blaze-session/src/own_process/cache.rs:92` | `probe` | store-calling |
| `blaze-session/src/own_process/cache.rs:196` | `opt_target` | store-calling |
| `blaze-session/src/own_process/cache.rs:342` | `save_opt_cas_with_inlined` | store-calling |
| `blaze-session/src/own_process/cache.rs:391` | `load_opt_cas_for_machine_with_deps` | store-calling |
| `blaze-session/src/own_process/cache.rs:464` | `local_code_extent` | store-calling |
| `blaze-session/src/own_process/cache.rs:513` | `load_opt_cas` | store-calling |
| `blaze-session/src/own_process/cache.rs:558` | `save_opt_cas_public` | store-calling |
| `blaze-session/src/own_process/cache.rs:580` | `save_opt_cas` | store-calling |
| `blaze-session/src/own_process/cache.rs:591` | `save_local_opt_record` | store-calling |
| `blaze-session/src/own_process/cache.rs:678` | `scan_exit_image` | pass-through |
| `blaze-session/src/own_process/cache.rs:699` | `resolve_image_opt_override` | pass-through |
| `blaze-session/src/own_process/test_support.rs:361` | `serve_procs` | pass-through |
| `blaze-session/src/own_process/test_support.rs:365` | `dispatch_compile` | pass-through |
| `blaze-session/src/own_process/test_support.rs:389` | `try_recv_compile` | pass-through |
| `blaze-session/src/own_process/test_support.rs:417` | `dispatch_tier_up` | pass-through |
| `blaze-session/src/own_process/test_support.rs:428` | `try_recv_tier_up` | pass-through |
| `blaze-session/src/reserve.rs:295` | `ask` | pass-through |
| `blaze-session/src/run_ids_tests.rs:1738` | `snapshot` | store-calling |
| `blaze-session/src/run_ids_tests.rs:1741` | `commit_for_body_reads` | store-calling |
| `blaze-session/src/run_ids_tests.rs:1744` | `get` | store-calling |
| `blaze-session/src/run_ids_tests.rs:1747` | `put` | pass-through |
| `blaze-session/src/run_ids_tests.rs:1751` | `put_parts` | pass-through |
| `blaze-session/src/run_ids_tests.rs:1755` | `put_record` | store-calling |
| `blaze-session/src/run_ids_tests.rs:1759` | `index_beside` | pass-through |
| `blaze-session/src/run_ids_tests.rs:1763` | `map_all_for_maintenance` | pass-through |
| `blaze-session/src/run_ids_tests.rs:1766` | `after_answer` | pass-through |
| `blaze-session/src/run_ids_tests.rs:1769` | `public_crates` | pass-through |
| `blaze-session/src/run_ids_tests.rs:1772` | `toolchain_crates` | pass-through |
| `blaze-session/src/run_ids_tests.rs:1775` | `keep_with_toolchain` | pass-through |
| `blaze-session/src/run_ids_tests.rs:1778` | `kept` | pass-through |
| `blaze-session/src/start_list.rs:1052` | `held` | store-calling |
| `blaze-session/src/start_list.rs:1073` | `write` | store-calling |
| `blaze-session/src/start_list.rs:1090` | `rooted_keys` | store-calling |
| `blaze-session/src/store.rs:966` | `old_home` | store-calling |
| `blaze-session/src/store.rs:1092` | `new` | store-calling |
| `blaze-session/src/store.rs:1380` | `put_head_parts` | pass-through |
| `blaze-session/src/store.rs:1384` | `stage_drive_parts` | store-calling |
| `blaze-session/src/store.rs:1406` | `named` | store-calling |
| `blaze-session/src/store.rs:1414` | `commit_puts` | pass-through |
| `blaze-session/src/store.rs:1420` | `commit_puts_par` | pass-through |
| `blaze-session/src/store.rs:1429` | `flush_puts` | pass-through |
| `blaze-session/src/store.rs:1435` | `flush_puts_par` | pass-through |
| `blaze-session/src/store.rs:1443` | `did_map_all` | pass-through |
| `blaze-session/src/store.rs:1453` | `snapshot_in` | store-calling |
| `blaze-session/src/store.rs:1459` | `lazy_snapshot_in` | pass-through |
| `blaze-session/src/store.rs:1466` | `pin` | store-calling |
| `blaze-session/src/store.rs:1476` | `keep_toolchain` | store-calling |
| `blaze-session/src/store.rs:1501` | `renew` | store-calling |
| `blaze-session/src/store.rs:1510` | `renew_one` | store-calling |
| `blaze-session/src/store.rs:1516` | `admit_extent` | store-calling |
| `blaze-session/src/store.rs:1528` | `put_local` | store-calling |
| `blaze-session/src/store.rs:1543` | `is_toolchain` | pass-through |
| `blaze-session/src/store.rs:1549` | `commit_for_body_reads` | pass-through |
| `blaze-session/src/store.rs:1554` | `snapshot` | store-calling |
| `blaze-session/src/store.rs:1559` | `lazy_snapshot` | pass-through |
| `blaze-session/src/store.rs:1564` | `public_crates` | pass-through |
| `blaze-session/src/store.rs:1568` | `toolchain_crates` | pass-through |
| `blaze-session/src/store.rs:1574` | `keep_with_toolchain` | pass-through |
| `blaze-session/src/store.rs:1582` | `kept` | pass-through |
| `blaze-session/src/store.rs:1593` | `get` | store-calling |
| `blaze-session/src/store.rs:1597` | `get_committed` | store-calling |
| `blaze-session/src/store.rs:1601` | `contains` | pass-through |
| `blaze-session/src/store.rs:1605` | `commits` | store-calling |
| `blaze-session/src/store.rs:1609` | `get_into` | pass-through |
| `blaze-session/src/store.rs:1616` | `put` | pass-through |
| `blaze-session/src/store.rs:1620` | `put_local_batch_with_crc` | store-calling |
| `blaze-session/src/store.rs:1653` | `put_parts` | pass-through |
| `blaze-session/src/store.rs:1657` | `put_record` | store-calling |
| `blaze-session/src/store.rs:1671` | `index_beside` | store-calling |
| `blaze-session/src/store.rs:1676` | `map_all_for_maintenance` | store-calling |
| `blaze-session/src/store.rs:1685` | `after_answer` | pass-through |
| `blaze-session/src/store/forms.rs:223` | `note_once` | store-calling |
| `blaze-session/src/store/plain_place.rs:169` | `open` | pass-through |
| `blaze-session/src/store/plain_place.rs:189` | `open_par` | pass-through |
| `blaze-session/src/store/plain_place.rs:201` | `open_par_at` | store-calling |
| `blaze-session/src/store/plain_place.rs:259` | `lent_with_checked` | store-calling |
| `blaze-session/src/store/plain_place.rs:322` | `live_record` | store-calling |
| `blaze-session/src/store/plain_place.rs:334` | `clear_live_records` | pass-through |
| `blaze-session/src/store/plain_place.rs:344` | `checkpoint` | pass-through |
| `blaze-session/src/store/plain_place.rs:349` | `checkpoint_par` | store-calling |
| `blaze-session/src/store/plain_place.rs:367` | `new` | store-calling |
| `blaze-session/src/store/plain_place.rs:371` | `planted` | store-calling |
| `blaze-session/src/store/plain_place.rs:380` | `is_public_writer` | pass-through |
| `blaze-session/src/store/plain_place.rs:386` | `namespace` | pass-through |
| `blaze-session/src/store/plain_place.rs:393` | `machine` | pass-through |
| `blaze-session/src/store/plain_place.rs:397` | `live_held` | store-calling |
| `blaze-session/src/store/plain_place.rs:408` | `get` | store-calling |
| `blaze-session/src/store/plain_place.rs:419` | `get_committed` | store-calling |
| `blaze-session/src/store/plain_place.rs:434` | `contains` | store-calling |
| `blaze-session/src/store/plain_place.rs:439` | `with_bytes` | store-calling |
| `blaze-session/src/store/plain_place.rs:449` | `flush_puts_if_large` | pass-through |
| `blaze-session/src/store/plain_place.rs:454` | `flush_puts_if_large_par` | store-calling |
| `blaze-session/src/store/plain_place.rs:473` | `flush_puts` | pass-through |
| `blaze-session/src/store/plain_place.rs:478` | `flush_puts_par` | pass-through |
| `blaze-session/src/store/plain_place.rs:484` | `commits` | pass-through |
| `blaze-session/src/store/plain_place.rs:489` | `kept_arenas` | pass-through |
| `blaze-session/src/store/plain_place.rs:496` | `put` | pass-through |
| `blaze-session/src/store/plain_place.rs:502` | `put_parts` | pass-through |
| `blaze-session/src/store/plain_place.rs:508` | `put_parts_par` | pass-through |
| `blaze-session/src/store/plain_place.rs:512` | `stage_drive_parts` | store-calling |
| `blaze-session/src/store/plain_place.rs:533` | `put_local_batch_par` | store-calling |
| `blaze-session/src/store/plain_place.rs:574` | `put_local_batch_with_crc_par` | store-calling |
| `blaze-session/src/store/plain_place.rs:582` | `put_local_batch_with_watermark` | store-calling |
| `blaze-session/src/store/plain_place.rs:614` | `put_record` | store-calling |
| `blaze-session/src/store/plain_place.rs:619` | `put_record_par` | store-calling |
| `blaze-session/src/store/plain_place.rs:637` | `root` | store-calling |
| `blaze-session/src/store/plain_place.rs:648` | `pin` | store-calling |
| `blaze-session/src/store/plain_place.rs:664` | `pin_through` | store-calling |
| `blaze-session/src/store/plain_place.rs:688` | `renew` | store-calling |
| `blaze-session/src/store/plain_place.rs:695` | `needs_housekeeping` | pass-through |
| `blaze-session/src/store/plain_place.rs:701` | `index_beside` | store-calling |
| `blaze-session/src/store/plain_place.rs:710` | `index_beside_presorted_batch_par` | store-calling |
| `blaze-session/src/store/plain_place.rs:720` | `beside` | store-calling |
| `blaze-session/src/store/plain_place.rs:727` | `lent` | store-calling |
| `blaze-session/src/store/plain_place.rs:734` | `map_all_for_maintenance` | pass-through |
| `blaze-session/src/store/plain_place.rs:739` | `map_all_par_for_maintenance` | store-calling |
| `blaze-session/src/store/plain_place.rs:744` | `commit` | pass-through |
| `blaze-session/src/store/plain_place.rs:750` | `commit_par` | store-calling |
| `blaze-session/src/store/plain_place.rs:761` | `flush_intermediate_par` | pass-through |
| `blaze-session/src/store/plain_place.rs:776` | `commit_intermediate` | store-calling |
| `blaze-session/src/store/plain_place.rs:790` | `note_commit` | pass-through |
| `blaze-session/src/store/plain_place.rs:798` | `snapshot_in` | store-calling |
| `blaze-session/src/store/plain_place.rs:806` | `lazy_snapshot_in` | store-calling |
| `blaze-session/src/store/plain_place.rs:813` | `counts` | store-calling |
| `blaze-session/src/store/plain_place.rs:899` | `after_answer` | store-calling |
| `blaze-session/src/store/plain_place.rs:911` | `after_answer_at` | store-calling |
| `blaze-session/src/store/plain_place.rs:922` | `after_answer_steps` | store-calling |
| `blaze-session/src/store/roots.rs:255` | `keep_program` | store-calling |
| `blaze-session/src/store/roots.rs:286` | `keep_run_ids_anchor` | store-calling |
| `blaze-session/src/store/roots.rs:312` | `renew_program` | store-calling |
| `blaze-session/src/store/roots.rs:321` | `keep_test_suite` | store-calling |
| `blaze-session/src/store/roots.rs:333` | `collect_code_keys_with_targets` | store-calling |
| `blaze-session/src/store/roots.rs:358` | `renew_warm_boot_image` | store-calling |
| `blaze-session/src/store/roots.rs:368` | `keep_warm_boot_image` | store-calling |
| `blaze-session/src/store/roots.rs:385` | `keep_warm_boot_image_with_placed` | store-calling |
| `blaze-session/src/store/roots.rs:411` | `toolchain_keys` | store-calling |
| `blaze-session/src/store/roots.rs:430` | `toolchain_target` | store-calling |
| `blaze-session/src/store/roots.rs:455` | `register_toolchain_targets` | store-calling |
| `blaze-session/src/store/roots.rs:531` | `keep_toolchain` | store-calling |
| `blaze-session/src/store/roots.rs:656` | `of` | store-calling |
| `blaze-session/src/test_cache.rs:665` | `load_split` | store-calling |
| `blaze-session/src/test_cache.rs:678` | `save_split` | store-calling |
| `blaze-session/src/test_cache.rs:904` | `load_verified_by_id` | store-calling |
| `blaze-session/src/test_cache.rs:930` | `read_verified` | store-calling |
| `blaze-session/src/test_cache.rs:960` | `cas_key_held` | store-calling |
| `blaze-session/src/test_cache.rs:971` | `keep_held_pairs` | store-calling |
| `blaze-session/src/test_cache.rs:987` | `save_verified_by_id` | store-calling |
| `blaze-session/src/test_cache.rs:1189` | `read_pass` | store-calling |
| `blaze-session/src/test_cache.rs:2271` | `open_with` | store-calling |
| `blaze-session/src/test_cache.rs:2463` | `suite_cert` | pass-through |
| `blaze-session/src/test_cache.rs:2469` | `rehashed_fns` | pass-through |
| `blaze-session/src/test_cache.rs:2474` | `set_owners` | pass-through |
| `blaze-session/src/test_cache.rs:2482` | `resolve_suite` | pass-through |
| `blaze-session/src/test_cache.rs:2498` | `load_verified` | pass-through |
| `blaze-session/src/test_cache.rs:2522` | `record_code_keys` | pass-through |
| `blaze-session/src/test_cache.rs:2541` | `record_verified` | pass-through |
| `blaze-session/src/test_cache.rs:2570` | `record_entered` | pass-through |
| `blaze-session/src/test_cache.rs:2604` | `record_reads` | pass-through |
| `blaze-session/src/test_cache.rs:2636` | `look` | pass-through |
| `blaze-session/src/test_cache.rs:2641` | `look_pass` | pass-through |
| `blaze-session/src/test_cache.rs:2689` | `put_pass_output` | store-calling |
| `blaze-session/src/test_cache.rs:2695` | `pass_output` | store-calling |
| `blaze-session/src/test_cache.rs:2710` | `commit` | pass-through |
| `blaze-session/src/test_cache.rs:2973` | `answer` | pass-through |
| `blaze-session/src/test_cache.rs:3048` | `file` | store-calling |
| `blaze-session/src/test_cache.rs:3059` | `flaky` | pass-through |
| `blaze-session/src/test_cache.rs:3063` | `head` | store-calling |
| `blaze-session/src/test_cache.rs:3075` | `postings` | store-calling |
| `blaze-session/src/test_cache.rs:3705` | `suite_state_bytes` | store-calling |
| `blaze-session/src/test_cache.rs:3718` | `prior_suite_certificate` | store-calling |
| `blaze-session/src/test_cache.rs:3739` | `load_suite_state` | store-calling |
| `blaze-session/src/test_drive.rs:707` | `drain_sink` | pass-through |
| `blaze-session/src/test_drive.rs:722` | `answer` | pass-through |
| `blaze-session/src/test_drive.rs:789` | `drive_pending` | direct-effect |
| `blaze-session/src/test_drive.rs:888` | `look_test_pass` | pass-through |
| `blaze-session/src/test_drive.rs:4649` | `with_backing_heads` | pass-through |
| `blaze-session/src/test_drive.rs:4658` | `with_nocapture` | pass-through |
| `blaze-session/src/test_drive.rs:4664` | `with_explicit_process_mode` | pass-through |
| `blaze-session/src/test_drive.rs:4670` | `is_suite_dirty` | pass-through |
| `blaze-session/src/test_drive.rs:4712` | `prepare_suites_with_opts` | store-calling |
| `blaze-session/src/test_drive.rs:5092` | `load_suite_verified_once` | pass-through |
| `blaze-session/src/test_drive.rs:5300` | `run_dirty` | store-calling |
| `blaze-session/src/tests/engine_ready_edit_tests.rs:97` | `edited` | pass-through |
| `blaze-session/src/tests/engine_ready_edit_tests.rs:216` | `checked_on` | pass-through |
| `blaze-session/src/tests/engine_ready_edit_tests.rs:226` | `checked_with_lines` | pass-through |
| `blaze-session/src/tests/engine_ready_edit_tests.rs:405` | `moduled_on` | pass-through |
| `blaze-session/src/tests/engine_ready_edit_tests.rs:534` | `written_on` | pass-through |

## Proposed Storage trait

`read_at`, `read_all`, `write`, `write_at`, `write_unsynced`, `append`, `barrier`, `sync`, `sync_dir`, `truncate`, `truncate_existing`, `sync_existing`, `rename`, `rename_unsynced`, `remove`, `list`, `stat`, `lock`, `unlock`, `map`, `map_write`, `allocate`, `wall_ns`, `boot`.

These are the minimal operations derived from live CAS production and `blaze-session` reserve: reads, whole/positional writes, durable/unsynced names, ordering, map/map-write, and locking. `write_unsynced` and `rename_unsynced` must stay separate from durable `write`/`rename` and from `sync_dir`; `barrier` is an ordering fence, not a durability sync. The CAS head and manifest use `Barrier`, `Sync`, `SyncDir`, and `RenameUnsynced` in explicit phases; never collapse them. `truncate_existing` and `sync_existing` reject missing names; `truncate`/`sync` are allowed to create them, so preserve this distinction (or express it as an explicit mode). `read_into/read_many/write_from/write_many` become loops only if a live caller is reintroduced (they have no CAS constructor now). `Timer` is scheduling, not storage; `Stat` is head identity; `Read`/`ReadAll` are separate convenience shapes on the same read seam. The current in-tree `blaze-cas/src/storage.rs:31` has a preliminary trait (read/len/read_at/write/create_dir_all/write_at/truncate/append/sync/sync_dir/rename/remove/list/facts/now_ns/try_lock); it lacks explicit unsynced, barrier and mapping/allocate contracts. `StorageDriver` is an adapter, not a new design implemented in this stage.

## Warm-run race

Reproduction: 0 failures / 200 warm `target/dev-fast/blaze run` invocations (cold run first, fresh HOME, `RUSTFLAGS` unset) while the detached full `cargo +nightly test --workspace --lib --bins --no-fail-fast` ran. The cold run exited 0 (`hello 43`, 23.17s); all 200 warm runs exited 0, and no `warmflake-<n>.txt` was generated. The full suite subsequently printed `DONE` (86 test binaries); it had 64 failures, exactly the baseline’s 60 `blaze-session` + 4 `blaze-ladder` failures, with no new or disappeared `(crate,test)` pairs. Crate-local results: core 499 passed (baseline 500; the deleted prewarm-helper test accounts for the difference), CAS 427 passed (baseline 427), zero failures in both. `cargo +nightly check --workspace --all-targets` exited 0; dev-fast CLI/launcher build exited 0. The warm status is `.work/storage-warm-status.txt`.

Historical evidence: `.work/smoke-new.txt:8` reports 19/20. The message itself is emitted at `crates/blaze-cli-store-ops/src/code_store.rs:179-182` (`STALE_MANIFEST`, “stale code store manifest after a concurrent commit; reopen the store before rooting code”). `ensure_persisted` checks disk generation at `:351`, then returns the error if held generation differs and `needs_commit()` is false (`:352-356`); if pending work exists it commits (`:357`), checks disk again (`:359`), and returns the same error if generations still differ (`:360-362`). `crates/blaze-cas/src/plain/lent.rs:1383-1390,1425-1435,1828,1922-1935` exposes the held generation, the disk probe and the empty-commit path. `crates/blaze-cas/src/plain/driven.rs:1380-1455` issues separate `Stat` and `Read` effects for the same head; `crates/blaze-cas/src/storage/driver.rs:249-255` executes each synchronously, so a concurrent replacement can land between them, and `head_identity_on_disk` does not retry/reconcile the inode and bytes. The two `ensure_persisted` checks are another non-atomic window: a concurrent writer can advance the head between probe and commit or between commit and second probe. The explicit stale-manifest return is therefore a concurrent-generation/adoption race, not proof of disk corruption; this run did not capture it, so its exact interleaving remains unobserved. No fix was made in this stage.

## Stage 2

The synchronous `Storage` seam is in `crates/blaze-cas/src/storage.rs`, with `StdStorage` in `storage/standard.rs` and `FaultStorage` in `storage/fault.rs`. Paths are relative to `StdStorage::new(root)`; the default backend retains the old process-relative/absolute convention for existing callers. `FaultStorage::seeded(seed)` is cloneable and shares its state. The following signatures are `io::Result`-returning unless shown otherwise (`&Path` is `std::path::Path`):

| Signature | Contract |
|---|---|
| `read_at(&self, path: &Path, at: u64, out: &mut [u8]) -> io::Result<usize>` | One read; `0` is EOF, short reads are allowed. |
| `read_all(&self, path: &Path) -> io::Result<Vec<u8>>` | Whole file; missing yields an empty vector. |
| `write(&self, path: &Path, bytes: &[u8]) -> io::Result<()>` | Atomic whole replacement, synced before publication and its directory synced afterwards. |
| `write_at(&self, path: &Path, at: u64, bytes: &[u8]) -> io::Result<()>` | Positional write; existing file required. |
| `write_unsynced(&self, path: &Path, bytes: &[u8]) -> io::Result<()>` | Atomic replacement, neither file nor name synced. |
| `append(&self, path: &Path, bytes: &[u8]) -> io::Result<()>` | Creates if missing; does not sync. |
| `barrier(&self, path: &Path) -> io::Result<()>` | Orders current writes before later file/name changes; not a durability sync. Creates if missing. |
| `sync(&self, path: &Path) -> io::Result<()>` | Syncs bytes, creating a missing file but not making its name durable. |
| `sync_dir(&self, dir: &Path) -> io::Result<()>` | Makes names in this directory durable. |
| `truncate(&self, path: &Path, len: u64) -> io::Result<()>` | Creates if missing. |
| `truncate_existing(&self, path: &Path, len: u64) -> io::Result<()>` | Missing is an error. |
| `sync_existing(&self, path: &Path) -> io::Result<()>` | Missing is an error. |
| `rename(&self, from: &Path, to: &Path) -> io::Result<()>` | Renames and syncs destination and, if different, source directories. |
| `rename_unsynced(&self, from: &Path, to: &Path) -> io::Result<()>` | Renames without directory syncs. |
| `remove(&self, path: &Path) -> io::Result<()>` | Removes a file; missing is harmless in `FaultStorage`. |
| `list(&self, dir: &Path) -> io::Result<Vec<PathBuf>>` | Sorted direct children, represented relative to the configured root. |
| `stat(&self, path: &Path) -> io::Result<Option<FileFacts>>` | `FileFacts`: `len`, `dir`, `modified_ns`, `changed_ns`, `ino`, `dev`. |
| `lock(&self, path: &Path, mode: LockMode) -> io::Result<LockResult>` | `LockMode::{Shared, Exclusive}`; `LockResult::{Locked(Lock), Contended}`; never waits. |
| `unlock(&self, lock: Lock) -> io::Result<()>` | Consumes the lock; dropping it also unlocks. |
| `map(&self, path: &Path, extent: Extent) -> io::Result<Map>` | `Extent::{Whole, Range { at, len }}`; `Map::bytes() -> &[u8]`. |
| `map_write(&self, path: &Path, len: u64) -> io::Result<MapWrite>` | Creates/zeros a file; `MapWrite::bytes_mut() -> &mut [u8]`; dropping publishes to the page cache, not stable storage. |
| `allocate(&self, path: &Path, len: u64) -> io::Result<()>` | Ensures at least `len` bytes, without shrinking. |
| `wall_ns(&self) -> u64` | Wall time in nanoseconds. |
| `boot(&self) -> Result<Boot, NoBoot>` | Stable in one boot; changes on a simulated crash. |

The trait also provides `read_up_to_at` and `read_exact_at`; existing stage-1 adapter/local-source callers retain `read`, `len`, `facts`, `now_ns`, `supports_direct_mmap`, `create_dir_all`, and `try_lock` until stage 3. The adapter itself is not ported in stage 2.

`FaultStorage` also exposes `crash()` (alias `crash_cut`), `fail_syncs(&Path)`, `repair_syncs()`, `fail_reads(&Path, u32)`, `short_reads(&Path, u32)`, `fail_next_reads(usize)`, `short_next_reads(usize)`, `fill(&Path, u64)`, `rot(&Path, u64, &[u8])`, `rot_file(&Path)`, `hold_lock(&Path, LockMode)`, `release_lock(&Path)`, `processes_died()`, `contents(&Path) -> Vec<u8>`, `exists(&Path) -> bool`, `delete(&Path)`, `change(&Path, &[u8])`, `advance(Duration)` and `advance_time_ns(u64)`. It models per-sector loss (including mixed old/new sectors and file lengths), undoable name changes, barriers and global flushes, flock, ENOSPC partial writes, read faults and corruption, virtual time and new boot identities. It does not port completion shuffling, the scheduler, processes, sockets, network or timers.

## Stage 3

- `plain/driven.rs` routes native store effects through `StorageDriver<StdStorage>`; the synchronous adapter translates the pure core's file instructions to `Storage`, including map/map-write, allocation, explicit existing-file operations, lock/unlock, durable/unsynced rename and barriers. The core's layout, recovery, journal/GC decisions stay pure; it still describes file instructions as `Effect` internally, and stage 4 can remove that internal representation and the driver compatibility boundary. Existing session and CLI store callers may still pass a `Driver`.
- `machine.rs` now publishes synchronously through `Storage`: sync the private record before renaming, then sync its destination directory; nested publication uses durable whole replacement. The obsolete typestate/FsRequest machine and its test-only graph were removed (no production callers); synchronous fault tests cover destination preservation and nested durability.
- The fault test harness is `FaultDriver` over `FaultStorage`. Phase commit, segment-cap recovery, resurrection, budget, ENOSPC/GC, bottom, lent and extent fault suites now use it. The older plain `tests.rs` scheduler/interleaving harness remains on `Sim` (its assertions depend on in-flight completion order); dedicated `StorageDriver` and `FaultStorage` tests exercise durable commits, crash cuts and head replacement. `storage/every_cut.rs` replays each write boundary with 128 crash seeds and checks WAL acknowledgement and barrier-before-rename publication. The old core `sim/every_cut.rs` remains for stage 5 together with the scheduler/injection APIs it also hosts.
- The `STALE_MANIFEST` race is closed at the store's head-identity boundary: `Storage::read_identity` binds inode metadata and bytes to the same open file on `StdStorage`, and under one lock on `FaultStorage`. The native driver bridge and `StorageDriver` use this operation; a concurrent replacement is seen wholly or on the next read, never as old inode plus new bytes. The fallback for legacy simulated drivers retains their stat/read behavior until stage 4. `storage_head_identity_reconciles_a_concurrent_publish_at_every_write_boundary` checks 48 publication boundaries and replaced head inodes.
- The native warm path retains mmap and the existing single-pread `get_into`; the stage-1 inventory found no live CAS `ReadMany`/`ReadInto` constructor. No parallel batch path was added without a live caller.

## Stage 4

- Commits: `394af9995f` (CLI code store, ladder fixture and CAS fault-backed fixtures) and `a8ce9172ce` (session generics, concrete store callers, std-backed fetch reservation and native listing fix). Both end with the required Copilot trailer. The branch is `std-own-allocapi` in `/home/cnf3rd/repos/blaze`.
- Removed 253 explicit `D: Driver` / `StoreD: Driver` declarations from session and CLI store operations (counted from the combined diff); session `CommandStore`, `PlainPlace`, `HomeCodeStore`, test cache, build and GC callers now take the concrete `StoreDriver`. The native backend is `StdStorage` and fault-backed tests share `FaultStorage`; direct storage head probes are counted without the old scheduler.
- Ported session reservation crash tests (5), CLI code-store tests (6), shared session build/store/engine fixtures, and CAS aligned/beside/index/reserved-tag/lent/driven/core fixtures to `FaultStorage`. The old `SharedSim` wrappers were deleted; the `CountingDriver` wrapper was replaced by a shared probe counter. No test was deleted; all tests were retained.
- Validation before the full suite: workspace `cargo +nightly check --workspace --all-targets` exited 0; CAS `plain::` 388 passed; CLI `code_store` 6 passed; session `reserve::` 5 passed; session `store:: gc:: build::` 117 passed and 4 failed, exactly the 4 baseline failures for `aot_link_publishes_cold_images_and_patches_warm_function_slots`, `lir_stub_write_before_publish_crash_resume_and_gc_dst`, `export_walk_blzlir02_survives_mid_walk_concurrent_gc_without_missing_built_lir`, and `keep_warm_boot_image_with_placed_preserves_placed_content_keys_under_gc`. Ladder test targets compiled.
- Native listing accepts both rooted-relative and already-root-prefixed paths. An initial full-suite attempt exposed the relative-root regression and was stopped; the follow-up CAS `plain::` run passed all 388 tests, including `standard_storage_reopens_a_committed_record`. Smoke: `SMOKE OK`, 20/20; cold 28.132s, warm 394ms, edited 535ms; 100 separate warm runs under full-suite load: 100/100, 246.83ms average, 158ms minimum, 654ms maximum.
- Final detached workspace suite: `DONE`, 86 test binaries; 64 baseline failures (60 session, 4 ladder), 0 new and 0 disappeared `(crate,test)` pairs. The baseline was refreshed from `.work/tests-new.txt`.
- Remainder implementation: CAS owns its pure `Effect`, `EffectKind`, `Done`, `DoneKind`, `Completion`, `Tag` and `Executor` in `instructions.rs`; production `StoreIo` executes each instruction synchronously through `Storage`. The old native `Driven::open` bridge and `storage/driver.rs` adapter were removed (the synchronous implementation is `storage/executor.rs`). `FaultIo` now backs every remaining CAS Sim fixture, including the legacy crash/interleaving harness; the virtual clock advances per instruction and timers, and unlocks cannot fail. No tests were deleted. All 432 CAS library tests passed, including `storage::every_cut` and the head-replacement race test.
- The requested external grep is empty, including comments; grouped-import AST inspection also found no external driver machinery imports. Workspace `cargo +nightly check --workspace --all-targets` exited 0. Final detached suite: `DONE`, 86 binaries, 64 baseline failures (60 session, 4 ladder), 0 new and 0 disappeared; baseline refreshed from `.work/tests-new.txt`. Final smoke: `SMOKE OK`, 20/20; cold 25.216s, warm 309ms, edited 347ms. 100 warm runs under full-suite load: 100/100, 159.99ms average, 134ms minimum, 455ms maximum.
- Stage 5 deletion inventory (no external users; internal core-only dependencies may remain): `Driver`, `Effect`, `EffectKind`, `Done`, `DoneKind`, `Completion`, `Tag`, `Native`, `Waker`, `Stalled`, `run_until_idle`; public modules `request`, `sim`, `threads`, `spans`, `wheel`, `world`, `dgram`, `sockopt`, and `listing`; private `net`, `region_alloc`, `journal`, `descriptors`, `host`, `fanotify`, `fsevents`, `watch`, `tags`, and `world/threads.rs` (delete together with their driver dependents). Keep live OS helpers: `wait`, `Mapping`/`MappingWrite`, `linked`, `FileName`/`DirName`/`Meta`, `run_signals`, `interrupt`, `claim_table`, `fs`, `boot`, `Extent`, `LockMode`, `IoError`, and `Command` (still used by session, CLI source and proc macro).

## Stage 5

- Commits: `0ccfc06fec` (`Delete blaze-core's effect driver, simulation and request machinery`) and `Delete blaze-core modules and items left without users`. Blaze-core Rust: 85,580 lines before, 21,943 after the first commit, 21,841 after the second; workspace Rust (the requested `git grep HEAD` count): 2,431,105. The core corpus now has 61 Rust sources; ZIR's corpus floor was updated from 126 to 61, retaining every remaining source and all record/digest checks.
- Deleted the core effect vocabulary, driver, simulation, request and network machinery, their dependent filesystem/process code, and obsolete driver tests. The two wait proof models `blocking` and `children` moved under `wait`; linked process spawning remains live. `wait`, `Mapping`/`MappingWrite`, `linked`, `FileName`/`DirName`/`Meta`, `run_signals`, `interrupt`, `claim_table`, `fs`, `boot`, `Extent`, `LockMode`, `IoError`, and `Command` remain for their live OS and workspace callers.
- The claim-table scheduler dependency was replaced by a native concurrent-owner test; its ordinary claim, waiter, unwind and cycle tests remain. Removed unused core Cargo dependencies and workspace-unique dead items. The external `blaze_core::{Driver,sim,threads,Effect,Native}` grep is empty.
- `cargo +nightly check --workspace --all-targets`: 0 errors. Core library: 138 passed; CAS: 432 passed (including `FaultStorage` and `every_cut`); ZIR: 217 passed.
- Full suite: 86 binaries; 64 baseline failures (60 session, 4 ladder), 0 new and 0 disappeared. The first full run exposed only ZIR's obsolete 126-source corpus floor; after reducing it to the actual 61, the final full run matched baseline exactly. The clean final output refreshed `.work/tests-baseline.txt`.
- Smoke: `SMOKE OK`, 20/20; cold 26.534s, warm 302ms, edited 381ms, check 695ms, test 184ms, build 157ms, built executable 93ms. 100 warm runs alongside the final full suite: 100/100, 0 failures, mean 277.69ms.
