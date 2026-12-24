# Memory and elapsed time

Each first pass starts a fresh s3graph process. Repeat is the median of two subsequent passes in that process. CPU and disk writes sum s3graph and RustFS. The two RSS columns are separate process peaks. Managed is the high-water reservation in this process. One suite contains all serial queries. A wave sends one request per connection.

## DKG · serial suite · 1 client

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 220.8 | 139.1 | 1911.5 | 1864.2 | 215 | 0.0 | 0 | 0.04 |
| first | Indexed count | 206.4 | 144.8 | 1538.8 | 1468.1 | 215 | 0.0 | 0 | 0.04 |
| first | Compact keys | 59.9 | 146.0 | 1395.2 | 1354.5 | 215 | 0.0 | 0 | 0.04 |
| first | Decoded LRU | 215.0 | 147.8 | 1806.7 | 1768.9 | 215 | 0.0 | 0 | 0.04 |
| first | Workspace | 96.8 | 149.6 | 4342.1 | 3841.0 | 250 | 65.2 | 439,632 | 41.26 |
| first | All four | 51.1 | 135.5 | 1232.0 | 1167.6 | 250 | 28.0 | 0 | 0.04 |
| repeat | Control | 247.1 | 140.0 | 1804.5 | 1747.4 | 4 | 0.0 | 0 | 0.04 |
| repeat | Indexed count | 229.0 | 145.4 | 1424.2 | 1363.6 | 4 | 0.0 | 0 | 0.05 |
| repeat | Compact keys | 90.8 | 146.0 | 1330.0 | 1264.2 | 4 | 0.0 | 0 | 0.04 |
| repeat | Decoded LRU | 233.4 | 148.0 | 1759.2 | 1696.5 | 4 | 0.0 | 0 | 0.04 |
| repeat | Workspace | 98.8 | 139.3 | 4251.8 | 3754.9 | 4 | 65.2 | 439,632 | 41.12 |
| repeat | All four | 74.8 | 135.6 | 1099.9 | 1032.3 | 4 | 28.3 | 0 | 0.04 |

## DKG · COUNT(*) · 1 client

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 200.1 | 135.9 | 492.0 | 477.9 | 172 | 0.0 | 0 | 0.01 |
| first | Indexed count | 11.1 | 134.5 | 55.7 | 12.7 | 5 | 0.0 | 0 | 0.01 |
| first | Compact keys | 41.8 | 135.5 | 336.6 | 320.4 | 172 | 0.0 | 0 | 0.01 |
| first | Decoded LRU | 200.8 | 135.8 | 491.5 | 482.4 | 172 | 0.0 | 0 | 0.01 |
| first | Workspace | 73.7 | 135.7 | 1263.3 | 1117.1 | 207 | 65.2 | 146,544 | 14.20 |
| first | All four | 11.0 | 135.6 | 46.7 | 14.9 | 5 | 0.0 | 0 | 0.01 |
| repeat | Control | 218.5 | 135.0 | 472.4 | 383.4 | 1 | 0.0 | 0 | 0.01 |
| repeat | Indexed count | 11.3 | 134.6 | 39.1 | 3.9 | 1 | 0.0 | 0 | 0.01 |
| repeat | Compact keys | 65.9 | 135.5 | 251.8 | 227.8 | 1 | 0.0 | 0 | 0.01 |
| repeat | Decoded LRU | 213.0 | 135.8 | 402.2 | 371.9 | 1 | 0.0 | 0 | 0.01 |
| repeat | Workspace | 88.4 | 135.2 | 1186.6 | 1024.2 | 1 | 65.2 | 146,544 | 13.74 |
| repeat | All four | 11.1 | 135.6 | 38.6 | 4.1 | 1 | 0.0 | 0 | 0.01 |

## DKG · COUNT(*) · 2 clients

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 375.8 | 137.4 | 715.7 | 1205.0 | 177 | 0.0 | 0 | 0.02 |
| first | Indexed count | 11.5 | 137.8 | 78.1 | 24.0 | 10 | 0.0 | 0 | 0.02 |
| first | Compact keys | 62.8 | 139.1 | 381.3 | 609.3 | 177 | 0.0 | 0 | 0.02 |
| first | Decoded LRU | 371.2 | 140.0 | 719.8 | 1174.9 | 177 | 0.0 | 0 | 0.02 |
| first | Workspace | 79.0 | 135.8 | 1879.5 | 2980.1 | 212 | 68.8 | 351,262 | 33.62 |
| first | All four | 11.7 | 136.3 | 112.8 | 28.1 | 10 | 0.0 | 0 | 0.02 |
| repeat | Control | 396.1 | 137.6 | 602.7 | 1059.2 | 2 | 0.0 | 0 | 0.02 |
| repeat | Indexed count | 12.0 | 137.8 | 59.4 | 9.1 | 2 | 0.0 | 0 | 0.02 |
| repeat | Compact keys | 87.2 | 139.1 | 435.7 | 509.1 | 2 | 0.0 | 0 | 0.02 |
| repeat | Decoded LRU | 391.9 | 140.1 | 545.3 | 984.0 | 2 | 0.0 | 0 | 0.03 |
| repeat | Workspace | 108.5 | 136.1 | 1766.2 | 2850.8 | 2 | 68.8 | 351,260 | 33.87 |
| repeat | All four | 12.4 | 136.5 | 70.6 | 16.1 | 2 | 0.0 | 0 | 0.02 |

## DKG · COUNT(*) · 4 clients

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 732.9 | 135.7 | 1171.8 | 3687.4 | 179 | 0.0 | 0 | 0.04 |
| first | Indexed count | 12.4 | 134.1 | 103.6 | 44.8 | 20 | 0.0 | 0 | 0.03 |
| first | Compact keys | 104.5 | 135.9 | 445.1 | 1212.5 | 183 | 0.0 | 0 | 0.03 |
| first | Decoded LRU | 711.2 | 141.1 | 1163.8 | 3760.9 | 175 | 0.0 | 0 | 0.05 |
| first | Workspace | 94.9 | 136.1 | 2406.7 | 7180.0 | 218 | 77.3 | 758,890 | 74.50 |
| first | All four | 12.2 | 134.7 | 189.7 | 47.3 | 8 | 0.0 | 0 | 0.03 |
| repeat | Control | 731.2 | 134.3 | 974.9 | 3367.1 | 4 | 0.0 | 0 | 0.04 |
| repeat | Indexed count | 12.7 | 134.2 | 114.3 | 23.9 | 4 | 0.0 | 0 | 0.03 |
| repeat | Compact keys | 128.2 | 135.9 | 359.3 | 1006.9 | 4 | 0.0 | 0 | 0.03 |
| repeat | Decoded LRU | 698.5 | 136.5 | 1057.8 | 3506.2 | 4 | 0.0 | 0 | 0.04 |
| repeat | Workspace | 134.2 | 136.2 | 2551.7 | 7441.2 | 4 | 77.3 | 758,832 | 74.18 |
| repeat | All four | 13.5 | 134.9 | 141.7 | 49.7 | 4 | 0.0 | 0 | 0.03 |

## DKG · COUNT(*) · 8 clients

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 1194.6 | 144.6 | 3111.1 | 16175.9 | 179 | 0.0 | 0 | 0.09 |
| first | Indexed count | 13.2 | 133.2 | 207.8 | 68.4 | 12 | 0.0 | 0 | 0.06 |
| first | Compact keys | 191.8 | 140.2 | 770.4 | 3114.0 | 179 | 0.0 | 0 | 0.06 |
| first | Decoded LRU | 1069.9 | 143.5 | 2999.9 | 16251.7 | 187 | 0.0 | 0 | 0.07 |
| first | Workspace | 147.1 | 138.0 | 5257.5 | 27589.6 | 218 | 92.0 | 1,576,898 | 155.75 |
| first | All four | 13.3 | 142.2 | 203.6 | 76.9 | 20 | 0.0 | 0 | 0.06 |
| repeat | Control | 1352.0 | 131.3 | 2508.7 | 14284.6 | 8 | 0.0 | 0 | 0.07 |
| repeat | Indexed count | 14.2 | 134.1 | 236.6 | 96.1 | 8 | 0.0 | 0 | 0.06 |
| repeat | Compact keys | 237.7 | 141.0 | 681.5 | 2752.2 | 8 | 0.0 | 0 | 0.07 |
| repeat | Decoded LRU | 1289.6 | 134.4 | 2263.9 | 12989.9 | 8 | 0.0 | 0 | 0.07 |
| repeat | Workspace | 167.8 | 140.4 | 5409.6 | 27206.3 | 8 | 92.4 | 1,576,194 | 153.86 |
| repeat | All four | 14.8 | 143.2 | 222.6 | 84.3 | 8 | 0.0 | 0 | 0.07 |

## DKG · COUNT(*) · 16 clients

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 2321.2 | 150.8 | 5412.5 | 32017.2 | 195 | 0.0 | 0 | 0.17 |
| first | Indexed count | 15.0 | 137.2 | 478.4 | 181.3 | 20 | 0.0 | 0 | 0.12 |
| first | Compact keys | 324.1 | 145.3 | 1376.3 | 6292.4 | 195 | 0.0 | 0 | 0.13 |
| first | Decoded LRU | 2279.6 | 148.7 | 5871.6 | 36029.3 | 195 | 0.0 | 0 | 0.13 |
| first | Workspace | 227.1 | 144.1 | 10744.4 | 62263.8 | 232 | 125.3 | 3,207,967 | 316.30 |
| first | All four | 15.6 | 145.1 | 532.3 | 219.3 | 24 | 0.0 | 0 | 0.12 |
| repeat | Control | 1985.6 | 133.7 | 4932.0 | 30363.5 | 16 | 0.0 | 0 | 0.14 |
| repeat | Indexed count | 16.3 | 138.6 | 430.6 | 165.6 | 16 | 0.0 | 0 | 0.13 |
| repeat | Compact keys | 345.2 | 146.5 | 1309.6 | 5820.6 | 16 | 0.0 | 0 | 0.13 |
| repeat | Decoded LRU | 2049.5 | 133.3 | 4730.0 | 30322.2 | 16 | 0.0 | 0 | 0.14 |
| repeat | Workspace | 273.1 | 146.0 | 10989.6 | 62258.0 | 16 | 126.3 | 3,206,510 | 263.67 |
| repeat | All four | 17.2 | 147.8 | 404.3 | 194.3 | 16 | 0.0 | 0 | 0.13 |

## DKG · COUNT(?s) · 1 client

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 200.8 | 138.3 | 505.4 | 477.7 | 172 | 0.0 | 0 | 0.01 |
| first | Indexed count | 196.2 | 142.4 | 468.5 | 447.1 | 172 | 0.0 | 0 | 0.01 |
| first | Compact keys | 41.5 | 145.7 | 364.4 | 325.6 | 172 | 0.0 | 0 | 0.01 |
| first | Decoded LRU | 200.9 | 147.9 | 512.4 | 460.0 | 172 | 0.0 | 0 | 0.01 |
| first | Workspace | 78.7 | 150.5 | 1327.1 | 1163.4 | 207 | 65.2 | 146,544 | 13.61 |
| first | All four | 43.9 | 151.7 | 357.3 | 326.2 | 207 | 28.0 | 0 | 0.01 |
| repeat | Control | 220.8 | 139.0 | 398.3 | 369.5 | 1 | 0.0 | 0 | 0.01 |
| repeat | Indexed count | 211.4 | 143.0 | 395.0 | 372.9 | 1 | 0.0 | 0 | 0.01 |
| repeat | Compact keys | 64.5 | 146.0 | 297.3 | 240.6 | 1 | 0.0 | 0 | 0.01 |
| repeat | Decoded LRU | 215.6 | 148.0 | 422.3 | 367.2 | 1 | 0.0 | 0 | 0.01 |
| repeat | Workspace | 87.7 | 150.7 | 1188.1 | 1030.2 | 1 | 65.2 | 146,544 | 13.78 |
| repeat | All four | 64.5 | 151.7 | 253.6 | 228.2 | 1 | 28.0 | 0 | 0.01 |

## DKG · COUNT(?s) · 8 clients

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 1176.5 | 154.2 | 2987.8 | 16171.0 | 185 | 0.0 | 0 | 0.07 |
| first | Indexed count | 1239.7 | 145.7 | 2808.5 | 15262.8 | 179 | 0.0 | 0 | 0.07 |
| first | Compact keys | 185.0 | 146.2 | 753.3 | 3021.5 | 179 | 0.0 | 0 | 0.07 |
| first | Decoded LRU | 1098.1 | 149.7 | 2953.4 | 13340.3 | 179 | 0.0 | 0 | 0.07 |
| first | Workspace | 153.2 | 143.9 | 5165.3 | 22048.8 | 214 | 92.0 | 1,576,892 | 155.33 |
| first | All four | 117.1 | 154.1 | 3852.3 | 19234.9 | 226 | 77.3 | 1,158,454 | 108.66 |
| repeat | Control | 1242.1 | 138.2 | 1980.1 | 9773.7 | 8 | 0.0 | 0 | 0.07 |
| repeat | Indexed count | 1361.0 | 144.4 | 2423.7 | 11935.8 | 8 | 0.0 | 0 | 0.07 |
| repeat | Compact keys | 257.3 | 146.7 | 665.2 | 2928.0 | 8 | 0.0 | 0 | 0.06 |
| repeat | Decoded LRU | 1189.4 | 139.2 | 2380.9 | 11115.8 | 8 | 0.0 | 0 | 0.07 |
| repeat | Workspace | 171.9 | 151.7 | 5631.9 | 23686.0 | 8 | 92.5 | 1,576,116 | 154.33 |
| repeat | All four | 131.4 | 154.3 | 4134.8 | 16767.6 | 8 | 77.3 | 1,195,940 | 113.52 |

## LUBM 1 · serial suite · 1 client

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 17.1 | 145.7 | 753.6 | 189.3 | 72 | 0.0 | 0 | 0.11 |
| first | Indexed count | 17.0 | 147.4 | 674.3 | 201.9 | 72 | 0.0 | 0 | 0.11 |
| first | Compact keys | 16.7 | 149.3 | 667.5 | 186.0 | 72 | 0.0 | 0 | 0.11 |
| first | Decoded LRU | 17.2 | 136.3 | 638.4 | 198.8 | 72 | 0.0 | 0 | 0.11 |
| first | Workspace | 16.8 | 118.0 | 641.8 | 204.5 | 72 | 0.8 | 0 | 0.11 |
| first | All four | 18.2 | 118.4 | 670.0 | 219.7 | 72 | 2.4 | 0 | 0.11 |
| repeat | Control | 19.4 | 146.8 | 658.8 | 190.1 | 14 | 0.0 | 0 | 0.13 |
| repeat | Indexed count | 20.0 | 147.8 | 707.1 | 171.5 | 14 | 0.0 | 0 | 0.13 |
| repeat | Compact keys | 19.4 | 143.9 | 613.8 | 177.3 | 14 | 0.0 | 0 | 0.11 |
| repeat | Decoded LRU | 18.9 | 136.5 | 644.6 | 187.4 | 14 | 0.0 | 0 | 0.13 |
| repeat | Workspace | 19.6 | 118.1 | 664.4 | 174.1 | 14 | 0.8 | 0 | 0.11 |
| repeat | All four | 19.8 | 118.5 | 616.2 | 174.8 | 14 | 2.5 | 0 | 0.11 |

## LUBM 1 · Q8 · 1 client

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 14.3 | 118.6 | 80.3 | 50.1 | 19 | 0.0 | 0 | 0.01 |
| first | Indexed count | 13.8 | 118.6 | 85.9 | 47.8 | 19 | 0.0 | 0 | 0.01 |
| first | Compact keys | 14.0 | 118.6 | 79.5 | 46.7 | 19 | 0.0 | 0 | 0.01 |
| first | Decoded LRU | 14.2 | 118.6 | 76.4 | 47.0 | 19 | 0.0 | 0 | 0.01 |
| first | Workspace | 14.1 | 118.7 | 77.7 | 48.5 | 19 | 0.8 | 0 | 0.01 |
| first | All four | 14.1 | 118.6 | 85.9 | 53.1 | 19 | 1.6 | 0 | 0.01 |
| repeat | Control | 15.1 | 118.6 | 68.8 | 37.6 | 1 | 0.0 | 0 | 0.01 |
| repeat | Indexed count | 15.7 | 118.6 | 63.7 | 35.8 | 1 | 0.0 | 0 | 0.01 |
| repeat | Compact keys | 15.6 | 118.6 | 63.6 | 35.7 | 1 | 0.0 | 0 | 0.01 |
| repeat | Decoded LRU | 15.4 | 118.7 | 69.8 | 35.3 | 1 | 0.0 | 0 | 0.01 |
| repeat | Workspace | 16.0 | 118.8 | 75.1 | 37.6 | 1 | 0.8 | 0 | 0.01 |
| repeat | All four | 15.3 | 118.6 | 62.6 | 36.1 | 1 | 1.6 | 0 | 0.01 |

## LUBM 1 · Q8 · 2 clients

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 17.2 | 119.7 | 114.0 | 101.2 | 21 | 0.0 | 0 | 0.02 |
| first | Indexed count | 16.8 | 119.8 | 115.5 | 94.8 | 21 | 0.0 | 0 | 0.02 |
| first | Compact keys | 16.1 | 119.9 | 107.2 | 89.0 | 21 | 0.0 | 0 | 0.02 |
| first | Decoded LRU | 15.5 | 120.0 | 102.6 | 86.6 | 21 | 0.0 | 0 | 0.02 |
| first | Workspace | 16.3 | 118.9 | 124.9 | 87.7 | 20 | 1.7 | 0 | 0.02 |
| first | All four | 16.0 | 119.0 | 112.9 | 89.5 | 21 | 2.4 | 0 | 0.02 |
| repeat | Control | 19.1 | 119.7 | 93.1 | 78.3 | 2 | 0.0 | 0 | 0.02 |
| repeat | Indexed count | 18.7 | 119.8 | 87.0 | 74.0 | 2 | 0.0 | 0 | 0.02 |
| repeat | Compact keys | 19.4 | 119.9 | 99.6 | 76.7 | 2 | 0.0 | 0 | 0.02 |
| repeat | Decoded LRU | 17.3 | 120.1 | 84.1 | 71.5 | 2 | 0.0 | 0 | 0.02 |
| repeat | Workspace | 18.5 | 118.9 | 95.9 | 75.4 | 2 | 1.7 | 0 | 0.02 |
| repeat | All four | 18.1 | 119.6 | 89.4 | 75.4 | 2 | 2.4 | 0 | 0.02 |

## LUBM 1 · Q8 · 4 clients

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 20.6 | 130.9 | 143.0 | 176.0 | 25 | 0.0 | 0 | 0.03 |
| first | Indexed count | 20.7 | 132.2 | 140.7 | 186.3 | 25 | 0.0 | 0 | 0.03 |
| first | Compact keys | 20.2 | 132.5 | 153.6 | 199.1 | 23 | 0.0 | 0 | 0.03 |
| first | Decoded LRU | 18.7 | 123.2 | 137.5 | 176.7 | 25 | 0.0 | 0 | 0.04 |
| first | Workspace | 20.4 | 126.3 | 163.0 | 198.9 | 24 | 3.3 | 0 | 0.03 |
| first | All four | 19.2 | 129.0 | 143.7 | 189.0 | 25 | 4.1 | 0 | 0.04 |
| repeat | Control | 23.6 | 131.0 | 144.2 | 178.2 | 4 | 0.0 | 0 | 0.03 |
| repeat | Indexed count | 23.5 | 132.3 | 148.0 | 180.5 | 4 | 0.0 | 0 | 0.03 |
| repeat | Compact keys | 22.9 | 132.6 | 133.5 | 168.8 | 4 | 0.0 | 0 | 0.03 |
| repeat | Decoded LRU | 20.4 | 124.7 | 120.4 | 151.7 | 4 | 0.0 | 0 | 0.03 |
| repeat | Workspace | 23.1 | 126.7 | 160.7 | 188.9 | 4 | 3.3 | 0 | 0.04 |
| repeat | All four | 20.9 | 129.5 | 141.0 | 174.7 | 4 | 4.1 | 0 | 0.04 |

## LUBM 1 · Q8 · 8 clients

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 27.2 | 143.0 | 290.2 | 437.9 | 26 | 0.0 | 0 | 0.06 |
| first | Indexed count | 27.0 | 143.5 | 227.7 | 386.7 | 27 | 0.0 | 0 | 0.07 |
| first | Compact keys | 26.7 | 135.8 | 239.0 | 380.5 | 27 | 0.0 | 0 | 0.06 |
| first | Decoded LRU | 22.2 | 138.9 | 243.0 | 404.6 | 26 | 0.0 | 0 | 0.06 |
| first | Workspace | 27.1 | 141.3 | 287.0 | 396.3 | 26 | 6.7 | 0 | 0.07 |
| first | All four | 22.5 | 142.5 | 224.9 | 364.0 | 26 | 7.4 | 0 | 0.06 |
| repeat | Control | 31.3 | 143.2 | 213.5 | 353.0 | 8 | 0.0 | 0 | 0.06 |
| repeat | Indexed count | 30.6 | 143.8 | 208.0 | 363.1 | 8 | 0.0 | 0 | 0.06 |
| repeat | Compact keys | 29.8 | 136.4 | 219.4 | 363.3 | 8 | 0.0 | 0 | 0.06 |
| repeat | Decoded LRU | 24.6 | 139.7 | 216.1 | 367.4 | 8 | 0.0 | 0 | 0.06 |
| repeat | Workspace | 30.8 | 141.5 | 224.5 | 358.9 | 8 | 6.7 | 0 | 0.06 |
| repeat | All four | 25.2 | 142.7 | 214.4 | 352.6 | 8 | 7.4 | 0 | 0.06 |

## LUBM 1 · Q8 · 16 clients

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 36.8 | 160.9 | 414.5 | 737.9 | 36 | 0.0 | 0 | 0.13 |
| first | Indexed count | 35.8 | 146.1 | 372.3 | 757.9 | 35 | 0.0 | 0 | 0.12 |
| first | Compact keys | 35.6 | 151.5 | 402.3 | 704.9 | 34 | 0.0 | 0 | 0.12 |
| first | Decoded LRU | 24.8 | 154.9 | 893.3 | 823.4 | 34 | 0.0 | 0 | 0.13 |
| first | Workspace | 35.8 | 155.8 | 394.8 | 793.1 | 34 | 13.4 | 0 | 0.13 |
| first | All four | 25.3 | 158.0 | 391.8 | 717.9 | 37 | 14.1 | 0 | 0.13 |
| repeat | Control | 40.0 | 161.1 | 385.1 | 698.6 | 16 | 0.0 | 0 | 0.12 |
| repeat | Indexed count | 40.5 | 147.9 | 398.5 | 705.1 | 16 | 0.0 | 0 | 0.13 |
| repeat | Compact keys | 40.2 | 153.0 | 429.3 | 710.5 | 16 | 0.0 | 0 | 0.13 |
| repeat | Decoded LRU | 27.1 | 154.2 | 407.6 | 741.6 | 16 | 0.0 | 0 | 0.12 |
| repeat | Workspace | 39.4 | 156.0 | 340.7 | 716.1 | 16 | 13.4 | 0 | 0.12 |
| repeat | All four | 27.2 | 158.7 | 372.8 | 678.7 | 16 | 14.1 | 0 | 0.12 |

## LUBM 10 · serial suite · 1 client

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 140.0 | 142.8 | 1744.6 | 1302.9 | 663 | 0.0 | 0 | 0.12 |
| first | Indexed count | 147.5 | 136.1 | 1738.8 | 1336.9 | 663 | 0.0 | 0 | 0.11 |
| first | Compact keys | 71.6 | 137.8 | 2196.4 | 1311.8 | 663 | 0.0 | 0 | 0.12 |
| first | Decoded LRU | 150.8 | 139.4 | 1684.0 | 1288.8 | 663 | 0.0 | 0 | 0.12 |
| first | Workspace | 135.4 | 138.2 | 2102.4 | 1554.0 | 831 | 65.3 | 53,749 | 4.36 |
| first | All four | 87.6 | 141.2 | 1648.3 | 1203.6 | 831 | 27.8 | 0 | 0.12 |
| repeat | Control | 165.9 | 135.7 | 1695.2 | 1147.9 | 14 | 0.0 | 0 | 0.13 |
| repeat | Indexed count | 179.6 | 136.3 | 1573.5 | 1097.6 | 14 | 0.0 | 0 | 0.12 |
| repeat | Compact keys | 127.2 | 138.1 | 1350.7 | 968.5 | 14 | 0.0 | 0 | 0.11 |
| repeat | Decoded LRU | 180.8 | 138.8 | 1449.0 | 1065.0 | 14 | 0.0 | 0 | 0.12 |
| repeat | Workspace | 178.0 | 138.2 | 1794.0 | 1266.3 | 14 | 65.3 | 53,749 | 4.38 |
| repeat | All four | 114.9 | 139.1 | 1378.9 | 953.7 | 14 | 30.2 | 0 | 0.12 |

## LUBM 10 · Q8 · 1 client

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 48.3 | 138.7 | 309.8 | 277.5 | 319 | 0.0 | 0 | 0.01 |
| first | Indexed count | 51.5 | 138.7 | 379.4 | 322.7 | 319 | 0.0 | 0 | 0.01 |
| first | Compact keys | 49.3 | 139.8 | 325.4 | 290.5 | 319 | 0.0 | 0 | 0.01 |
| first | Decoded LRU | 47.7 | 139.9 | 322.0 | 276.8 | 319 | 0.0 | 0 | 0.01 |
| first | Workspace | 38.6 | 140.0 | 328.6 | 289.6 | 361 | 6.7 | 0 | 0.01 |
| first | All four | 49.2 | 137.0 | 341.4 | 303.8 | 361 | 17.5 | 0 | 0.01 |
| repeat | Control | 71.2 | 138.7 | 208.5 | 174.3 | 1 | 0.0 | 0 | 0.01 |
| repeat | Indexed count | 69.8 | 138.7 | 207.2 | 178.8 | 1 | 0.0 | 0 | 0.01 |
| repeat | Compact keys | 72.9 | 139.8 | 202.6 | 176.8 | 1 | 0.0 | 0 | 0.01 |
| repeat | Decoded LRU | 59.6 | 139.9 | 199.7 | 165.1 | 1 | 0.0 | 0 | 0.01 |
| repeat | Workspace | 56.0 | 140.0 | 239.8 | 197.0 | 1 | 6.7 | 0 | 0.01 |
| repeat | All four | 66.6 | 137.0 | 195.9 | 168.9 | 1 | 17.5 | 0 | 0.01 |

## LUBM 10 · Q8 · 2 clients

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 74.0 | 139.9 | 401.8 | 535.4 | 322 | 0.0 | 0 | 0.02 |
| first | Indexed count | 77.6 | 140.0 | 369.5 | 522.3 | 322 | 0.0 | 0 | 0.02 |
| first | Compact keys | 73.8 | 140.2 | 348.3 | 484.8 | 322 | 0.0 | 0 | 0.02 |
| first | Decoded LRU | 66.3 | 139.7 | 350.9 | 486.9 | 322 | 0.0 | 0 | 0.02 |
| first | Workspace | 69.3 | 140.2 | 390.0 | 523.0 | 364 | 13.4 | 0 | 0.02 |
| first | All four | 66.7 | 139.7 | 386.1 | 522.6 | 364 | 24.2 | 0 | 0.02 |
| repeat | Control | 101.0 | 139.9 | 254.4 | 378.9 | 2 | 0.0 | 0 | 0.02 |
| repeat | Indexed count | 113.0 | 140.0 | 238.3 | 373.6 | 2 | 0.0 | 0 | 0.02 |
| repeat | Compact keys | 98.4 | 140.2 | 262.5 | 384.3 | 2 | 0.0 | 0 | 0.02 |
| repeat | Decoded LRU | 88.7 | 139.7 | 235.7 | 351.2 | 2 | 0.0 | 0 | 0.02 |
| repeat | Workspace | 92.0 | 140.1 | 247.8 | 375.4 | 2 | 13.4 | 0 | 0.02 |
| repeat | All four | 88.7 | 139.7 | 243.2 | 359.0 | 2 | 24.2 | 0 | 0.02 |

## LUBM 10 · Q8 · 4 clients

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 126.8 | 152.1 | 440.6 | 1056.1 | 324 | 0.0 | 0 | 0.03 |
| first | Indexed count | 135.0 | 153.9 | 2515.2 | 9307.2 | 324 | 0.0 | 0 | 0.04 |
| first | Compact keys | 123.9 | 153.6 | 1947.1 | 7109.5 | 326 | 0.0 | 0 | 0.04 |
| first | Decoded LRU | 104.7 | 142.8 | 2740.2 | 10217.0 | 324 | 0.0 | 0 | 0.04 |
| first | Workspace | 104.6 | 147.5 | 851.3 | 2679.5 | 368 | 26.9 | 0 | 0.04 |
| first | All four | 99.2 | 149.9 | 470.0 | 1196.4 | 364 | 37.6 | 0 | 0.03 |
| repeat | Control | 156.4 | 152.1 | 305.4 | 828.8 | 4 | 0.0 | 0 | 0.03 |
| repeat | Indexed count | 169.1 | 153.9 | 342.8 | 931.4 | 4 | 0.0 | 0 | 0.03 |
| repeat | Compact keys | 147.5 | 153.7 | 312.4 | 863.1 | 4 | 0.0 | 0 | 0.03 |
| repeat | Decoded LRU | 128.0 | 144.5 | 331.6 | 897.4 | 4 | 0.0 | 0 | 0.03 |
| repeat | Workspace | 125.8 | 147.5 | 465.6 | 1450.7 | 4 | 26.9 | 0 | 0.03 |
| repeat | All four | 123.0 | 150.1 | 302.9 | 825.9 | 4 | 37.6 | 0 | 0.03 |

## LUBM 10 · Q8 · 8 clients

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 244.7 | 171.4 | 783.4 | 2918.3 | 326 | 0.0 | 0 | 0.07 |
| first | Indexed count | 233.1 | 166.0 | 763.4 | 2909.3 | 326 | 0.0 | 0 | 0.07 |
| first | Compact keys | 240.3 | 158.7 | 687.9 | 2807.6 | 328 | 0.0 | 0 | 0.07 |
| first | Decoded LRU | 164.3 | 161.2 | 1417.7 | 6097.5 | 330 | 0.0 | 0 | 0.08 |
| first | Workspace | 196.8 | 164.8 | 791.1 | 3376.5 | 370 | 53.7 | 0 | 0.07 |
| first | All four | 177.2 | 167.9 | 2160.2 | 9359.4 | 368 | 64.0 | 851,272 | 24.09 |
| repeat | Control | 313.7 | 171.4 | 540.3 | 2246.3 | 8 | 0.0 | 0 | 0.06 |
| repeat | Indexed count | 292.7 | 166.1 | 518.1 | 2064.3 | 8 | 0.0 | 0 | 0.06 |
| repeat | Compact keys | 309.1 | 158.2 | 518.4 | 2100.5 | 8 | 0.0 | 0 | 0.07 |
| repeat | Decoded LRU | 219.6 | 161.6 | 489.0 | 2005.1 | 8 | 0.0 | 0 | 0.06 |
| repeat | Workspace | 238.4 | 165.0 | 576.3 | 2597.9 | 8 | 53.7 | 0 | 0.06 |
| repeat | All four | 228.9 | 168.2 | 645.8 | 2602.5 | 8 | 64.0 | 0 | 0.06 |

## LUBM 10 · Q8 · 16 clients

| Stage | Option | App MiB | RustFS MiB | Wall ms | CPU ms | GET | Managed MiB | Keys spilled | Disk write MiB |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| first | Control | 436.2 | 177.1 | 1507.0 | 8358.7 | 342 | 0.0 | 0 | 0.13 |
| first | Indexed count | 429.3 | 169.3 | 1448.5 | 7047.6 | 334 | 0.0 | 0 | 0.13 |
| first | Compact keys | 445.4 | 168.8 | 1457.5 | 7113.0 | 334 | 0.0 | 0 | 0.13 |
| first | Decoded LRU | 290.4 | 172.6 | 1292.8 | 6026.4 | 334 | 0.0 | 0 | 0.13 |
| first | Workspace | 363.8 | 173.4 | 4915.1 | 18309.1 | 376 | 69.1 | 4,998,144 | 84.18 |
| first | All four | 325.0 | 171.6 | 4650.5 | 17106.6 | 376 | 79.1 | 4,998,144 | 83.95 |
| repeat | Control | 476.0 | 177.2 | 1070.2 | 4707.6 | 16 | 0.0 | 0 | 0.13 |
| repeat | Indexed count | 502.3 | 166.5 | 886.7 | 4229.2 | 16 | 0.0 | 0 | 0.13 |
| repeat | Compact keys | 519.8 | 169.4 | 844.6 | 4119.4 | 16 | 0.0 | 0 | 0.13 |
| repeat | Decoded LRU | 370.3 | 172.9 | 951.3 | 4163.1 | 16 | 0.0 | 0 | 0.13 |
| repeat | Workspace | 441.1 | 166.4 | 3579.0 | 12305.0 | 16 | 73.1 | 3,978,538 | 62.21 |
| repeat | All four | 424.8 | 172.4 | 5822.9 | 15450.9 | 16 | 83.8 | 4,998,307 | 89.87 |

## Eight concurrent DKG scans by workspace MiB (0 disables reservations)

| Setting | Stage | App MiB | RustFS MiB | Wall ms | Keys spilled | App disk write MiB |
|---|---|---:|---:|---:|---:|---:|
| 128 | first | 114.0 | 146.5 | 3838.3 | 1,158,658 | 109.47 |
| 128 | repeat | 123.3 | 142.6 | 4505.4 | 1,193,582 | 112.33 |
| 192 | first | 115.8 | 144.9 | 3041.0 | 868,689 | 85.10 |
| 192 | repeat | 144.1 | 143.7 | 3397.8 | 927,332 | 89.79 |
| 256 | first | 150.2 | 143.1 | 2470.8 | 621,152 | 57.30 |
| 256 | repeat | 167.9 | 144.9 | 2652.8 | 659,718 | 61.66 |
| 320 | first | 154.8 | 146.9 | 1940.7 | 411,323 | 36.62 |
| 320 | repeat | 184.8 | 147.9 | 1864.8 | 417,752 | 39.37 |
| 384 | first | 152.3 | 151.1 | 1400.6 | 161,085 | 13.79 |
| 384 | repeat | 180.3 | 150.5 | 1350.2 | 173,120 | 14.72 |
| 448 | first | 137.9 | 141.3 | 872.1 | 0 | 0.00 |
| 448 | repeat | 183.5 | 141.9 | 711.7 | 0 | 0.00 |
| 512 | first | 128.1 | 144.3 | 740.1 | 0 | 0.00 |
| 512 | repeat | 184.9 | 144.5 | 694.6 | 0 | 0.00 |
| 0 | first | 135.2 | 143.0 | 719.5 | 0 | 0.00 |
| 0 | repeat | 187.2 | 143.6 | 644.0 | 0 | 0.00 |

## 250,001 unique matches across two overlapping sections

| Setting | Stage | App MiB | RustFS MiB | Wall ms | Keys spilled | App disk write MiB |
|---|---|---:|---:|---:|---:|---:|
| compact | first | 48.1 | 138.8 | 332.0 | 0 | 0.00 |
| compact | repeat | 59.0 | 138.9 | 311.7 | 0 | 0.00 |
| budget | first | 45.7 | 139.6 | 2045.1 | 232,961 | 22.39 |
| budget | repeat | 51.4 | 141.5 | 1938.1 | 232,961 | 22.52 |
| both | first | 38.3 | 143.0 | 689.6 | 54,930 | 5.11 |
| both | repeat | 51.0 | 143.1 | 692.9 | 54,930 | 5.18 |
