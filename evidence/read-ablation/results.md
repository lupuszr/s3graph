# HTTP read results

All 2,340 HTTP responses matched the expected RDF bindings.
Values are medians of three runs per condition. Negative time deltas mean faster reads.
See [method and interpretation](README.md) for measurement boundaries.

## Stored data

| Fixture | Objects | S3 payload, MiB | RustFS disk, MiB before / after | Remaining after cleanup |
|---|---:|---:|---:|---:|
| LUBM 1 | 5 | 2.474 | 10.578 / 10.582 | 0 |
| DKG agents | 222 | 8.262 | 16.980 / 16.980 | 0 |
| LUBM 10 | 52 | 30.265 | 38.602 / 38.602 | 0 |
| 32 objects | 65 | 0.174 | 8.445 / 8.441 | 0 |

## DKG agents

### Serial, first

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 1932.6 | +0.0% | 571 | 563 | 0 | 0 | 7875.5 | 1888.3 | 362.7 | 0 / 40 |
| 16 MiB cache | 1817.4 | -6.0% | 215 | 207 | 0 | 356 | 2774.7 | 1783.0 | 371.0 | 0 / 40 |
| Singleflight | 1877.6 | -2.8% | 571 | 563 | 0 | 0 | 7875.5 | 1846.8 | 359.8 | 0 / 40 |
| Shared pool | 1897.6 | -1.8% | 571 | 563 | 0 | 0 | 7875.5 | 1845.8 | 362.3 | 0 / 40 |
| Reduced diagnostics | 1895.3 | -1.9% | 571 | 563 | 0 | 0 | 7875.5 | 1879.7 | 356.2 | 704 / 40 |
| All four | 1860.9 | -3.7% | 215 | 207 | 0 | 356 | 2774.7 | 1764.3 | 370.3 | 0 / 40 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 1877.9–1954.7 | 1736.7 | 151.7 | 212.9 | 151.2 | 0.000 |
| 16 MiB cache | 1775.5–1827.8 | 1698.9 | 78.3 | 215.6 | 150.5 | 2.703 |
| Singleflight | 1862.3–1962.0 | 1718.7 | 128.4 | 207.4 | 152.5 | 0.000 |
| Shared pool | 1866.2–2207.7 | 1720.1 | 126.1 | 207.7 | 153.0 | 0.000 |
| Reduced diagnostics | 1886.9–1945.5 | 1741.4 | 138.4 | 208.6 | 149.3 | 0.000 |
| All four | 1785.4–1962.7 | 1690.1 | 74.1 | 217.0 | 150.5 | 2.703 |

### Serial, repeat

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 1851.0 | +0.0% | 567 | 563 | 0 | 0 | 7837.9 | 1824.5 | 369.6 | 0 / 40 |
| 16 MiB cache | 1696.7 | -8.3% | 4 | 0 | 0 | 563 | 0.4 | 1648.4 | 390.1 | 0 / 36 |
| Singleflight | 1915.8 | +3.5% | 567 | 563 | 0 | 0 | 7837.9 | 1873.7 | 376.9 | 0 / 40 |
| Shared pool | 1863.4 | +0.7% | 567 | 563 | 0 | 0 | 7837.9 | 1837.2 | 374.0 | 0 / 40 |
| Reduced diagnostics | 1842.7 | -0.4% | 567 | 563 | 0 | 0 | 7837.9 | 1829.1 | 368.0 | 52 / 40 |
| All four | 1712.0 | -7.5% | 4 | 0 | 0 | 563 | 0.4 | 1646.8 | 392.0 | 0 / 40 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 1841.2–1903.5 | 1700.0 | 124.6 | 222.9 | 151.8 | 0.000 |
| 16 MiB cache | 1687.1–1740.6 | 1631.1 | 18.4 | 234.9 | 150.6 | 2.703 |
| Singleflight | 1872.5–1968.6 | 1732.1 | 131.4 | 223.2 | 153.3 | 0.000 |
| Shared pool | 1825.7–2304.5 | 1709.4 | 127.7 | 209.5 | 153.3 | 0.000 |
| Reduced diagnostics | 1842.0–1851.4 | 1704.3 | 124.6 | 214.3 | 151.7 | 0.000 |
| All four | 1697.2–1731.5 | 1626.7 | 18.5 | 243.9 | 150.8 | 2.703 |

### Eight simultaneous clients, first

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 2696.9 | +0.0% | 1348 | 1336 | 0 | 0 | 20071.9 | 15345.8 | 1252.5 | 0 / 72 |
| 16 MiB cache | 2845.7 | +5.5% | 611 | 595 | 0 | 741 | 11162.6 | 15485.3 | 1498.0 | 0 / 72 |
| Singleflight | 2626.5 | -2.6% | 1001 | 985 | 351 | 0 | 14573.2 | 14468.1 | 1521.4 | 272 / 72 |
| Shared pool | 2865.6 | +6.3% | 1352 | 1336 | 0 | 0 | 20109.5 | 15468.8 | 1329.4 | 0 / 72 |
| Reduced diagnostics | 2739.8 | +1.6% | 1348 | 1336 | 0 | 0 | 20071.9 | 14292.0 | 1408.9 | 0 / 72 |
| All four | 2880.3 | +6.8% | 183 | 167 | 389 | 780 | 2580.1 | 14159.2 | 1343.6 | 0 / 72 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 2551.7–2965.5 | 14755.8 | 604.6 | 1103.6 | 153.6 | 0.000 |
| 16 MiB cache | 2838.9–2985.4 | 15134.1 | 355.7 | 1346.4 | 151.6 | 2.470 |
| Singleflight | 2450.9–2798.2 | 13970.7 | 497.4 | 1367.8 | 153.7 | 0.000 |
| Shared pool | 2608.6–2888.7 | 14861.9 | 583.9 | 1181.0 | 148.5 | 0.000 |
| Reduced diagnostics | 2697.4–2901.1 | 13673.3 | 618.6 | 1253.2 | 155.7 | 0.000 |
| All four | 2720.1–2932.1 | 14000.7 | 173.5 | 1194.8 | 151.5 | 2.470 |

### Eight simultaneous clients, repeat

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 2532.5 | +0.0% | 1344 | 1336 | 0 | 0 | 20034.3 | 14060.1 | 1432.7 | 4 / 72 |
| 16 MiB cache | 2252.4 | -11.1% | 8 | 0 | 0 | 1336 | 0.8 | 13786.5 | 1437.0 | 364 / 72 |
| Singleflight | 2728.0 | +7.7% | 1111 | 1103 | 233 | 0 | 16230.5 | 15641.1 | 1482.6 | 0 / 72 |
| Shared pool | 2872.6 | +13.4% | 1344 | 1336 | 0 | 0 | 20034.3 | 16239.2 | 1399.7 | 20 / 72 |
| Reduced diagnostics | 2660.9 | +5.1% | 1344 | 1336 | 0 | 0 | 20034.3 | 15179.9 | 1450.2 | 0 / 72 |
| All four | 2369.7 | -6.4% | 8 | 0 | 0 | 1336 | 0.8 | 12607.7 | 1392.4 | 0 / 72 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 2434.5–2747.1 | 13506.7 | 573.9 | 1284.3 | 150.2 | 0.000 |
| 16 MiB cache | 2165.8–2334.8 | 13693.9 | 92.6 | 1296.2 | 151.7 | 2.470 |
| Singleflight | 2271.5–2762.2 | 15078.6 | 562.4 | 1330.0 | 152.7 | 0.000 |
| Shared pool | 2484.5–2991.4 | 15649.9 | 589.3 | 1250.4 | 145.8 | 0.000 |
| Reduced diagnostics | 2591.6–2742.0 | 14592.1 | 587.7 | 1295.2 | 153.4 | 0.000 |
| All four | 2103.3–2393.4 | 12556.0 | 55.9 | 1243.1 | 149.3 | 2.470 |


## LUBM 1

### Serial, first

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 659.4 | +0.0% | 163 | 148 | 0 | 0 | 1322.7 | 191.7 | 171.7 | 0 / 116 |
| 16 MiB cache | 621.2 | -5.8% | 72 | 57 | 0 | 91 | 763.5 | 193.8 | 183.9 | 16 / 116 |
| Singleflight | 644.8 | -2.2% | 163 | 148 | 0 | 0 | 1322.7 | 222.6 | 186.4 | 0 / 116 |
| Shared pool | 711.6 | +7.9% | 163 | 148 | 0 | 0 | 1322.7 | 243.1 | 194.1 | 0 / 116 |
| Reduced diagnostics | 743.2 | +12.7% | 163 | 148 | 0 | 0 | 1322.7 | 250.5 | 188.9 | 0 / 120 |
| All four | 632.1 | -4.1% | 72 | 57 | 0 | 91 | 763.5 | 207.0 | 199.8 | 4 / 112 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 599.8–681.5 | 103.5 | 88.3 | 16.3 | 156.4 | 0.000 |
| 16 MiB cache | 620.5–699.1 | 115.9 | 77.9 | 16.2 | 167.6 | 0.748 |
| Singleflight | 634.9–700.2 | 112.5 | 114.1 | 16.1 | 170.3 | 0.000 |
| Shared pool | 651.1–739.7 | 110.3 | 129.6 | 16.9 | 177.2 | 0.000 |
| Reduced diagnostics | 667.2–2186.6 | 116.2 | 134.4 | 17.1 | 172.7 | 0.000 |
| All four | 620.6–674.8 | 109.3 | 97.7 | 17.2 | 183.3 | 0.748 |

### Serial, repeat

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 702.9 | +0.0% | 162 | 148 | 0 | 0 | 1318.2 | 228.1 | 174.4 | 12 / 116 |
| 16 MiB cache | 668.4 | -4.9% | 14 | 0 | 0 | 148 | 1.3 | 208.5 | 186.7 | 0 / 116 |
| Singleflight | 660.2 | -6.1% | 162 | 148 | 0 | 0 | 1318.2 | 228.9 | 187.7 | 0 / 112 |
| Shared pool | 646.5 | -8.0% | 162 | 148 | 0 | 0 | 1318.2 | 235.5 | 190.4 | 0 / 112 |
| Reduced diagnostics | 691.9 | -1.6% | 162 | 148 | 0 | 0 | 1318.2 | 232.2 | 190.0 | 0 / 112 |
| All four | 650.3 | -7.5% | 14 | 0 | 0 | 148 | 1.3 | 219.3 | 192.1 | 28 / 116 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 657.9–769.7 | 109.0 | 119.1 | 17.9 | 156.5 | 0.000 |
| 16 MiB cache | 637.7–677.8 | 122.3 | 85.6 | 18.6 | 168.1 | 0.748 |
| Singleflight | 616.1–676.0 | 111.3 | 118.1 | 17.4 | 170.3 | 0.000 |
| Shared pool | 622.3–707.5 | 109.0 | 120.5 | 18.5 | 171.7 | 0.000 |
| Reduced diagnostics | 657.6–728.4 | 110.0 | 113.2 | 18.5 | 172.8 | 0.000 |
| All four | 631.1–706.1 | 126.6 | 92.7 | 19.9 | 172.2 | 0.748 |

### Eight simultaneous clients, first

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 258.5 | +0.0% | 145 | 136 | 0 | 0 | 1622.9 | 449.4 | 191.0 | 4 / 64 |
| 16 MiB cache | 245.6 | -5.0% | 49 | 40 | 0 | 96 | 427.0 | 421.4 | 197.7 | 0 / 64 |
| Singleflight | 240.6 | -7.0% | 87 | 78 | 58 | 0 | 926.1 | 408.2 | 197.5 | 0 / 64 |
| Shared pool | 260.1 | +0.6% | 145 | 136 | 0 | 0 | 1622.9 | 489.9 | 200.0 | 4 / 68 |
| Reduced diagnostics | 243.3 | -5.9% | 145 | 136 | 0 | 0 | 1622.9 | 442.9 | 204.6 | 0 / 64 |
| All four | 248.9 | -3.7% | 27 | 17 | 22 | 97 | 212.0 | 417.6 | 199.6 | 8 / 64 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 248.8–265.8 | 330.3 | 118.7 | 27.9 | 162.6 | 0.000 |
| 16 MiB cache | 229.3–251.4 | 348.0 | 72.7 | 27.5 | 170.8 | 0.200 |
| Singleflight | 238.4–259.8 | 317.7 | 90.5 | 26.6 | 170.8 | 0.000 |
| Shared pool | 220.6–264.4 | 354.8 | 128.4 | 28.3 | 171.9 | 0.000 |
| Reduced diagnostics | 239.4–283.8 | 326.9 | 116.9 | 27.5 | 177.2 | 0.000 |
| All four | 247.7–249.7 | 345.6 | 71.8 | 27.3 | 172.2 | 0.200 |

### Eight simultaneous clients, repeat

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 221.2 | +0.0% | 144 | 136 | 0 | 0 | 1618.3 | 429.0 | 197.2 | 0 / 64 |
| 16 MiB cache | 223.6 | +1.1% | 8 | 0 | 0 | 136 | 0.8 | 392.0 | 201.6 | 0 / 68 |
| Singleflight | 227.0 | +2.7% | 78 | 70 | 66 | 0 | 824.0 | 417.4 | 202.0 | 0 / 64 |
| Shared pool | 227.7 | +3.0% | 144 | 136 | 0 | 0 | 1618.3 | 439.0 | 200.5 | 0 / 64 |
| Reduced diagnostics | 243.6 | +10.1% | 144 | 136 | 0 | 0 | 1618.3 | 431.2 | 208.8 | 0 / 68 |
| All four | 204.3 | -7.6% | 8 | 0 | 0 | 136 | 0.8 | 355.6 | 202.3 | 0 / 64 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 217.1–222.0 | 328.0 | 106.1 | 30.8 | 166.4 | 0.000 |
| 16 MiB cache | 205.4–299.8 | 338.8 | 60.3 | 30.4 | 171.1 | 0.200 |
| Singleflight | 225.2–464.2 | 331.9 | 87.3 | 30.1 | 171.6 | 0.000 |
| Shared pool | 217.2–231.1 | 322.2 | 116.8 | 31.0 | 170.2 | 0.000 |
| Reduced diagnostics | 223.5–244.8 | 324.1 | 107.1 | 30.0 | 177.2 | 0.000 |
| All four | 200.7–217.8 | 311.3 | 47.4 | 30.0 | 172.3 | 0.200 |


## LUBM 10

### Serial, first

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 2013.2 | +0.0% | 1501 | 1485 | 0 | 0 | 14458.5 | 1559.9 | 290.7 | 16 / 120 |
| 16 MiB cache | 1784.0 | -11.4% | 663 | 647 | 0 | 838 | 8687.5 | 1324.0 | 328.4 | 16 / 120 |
| Singleflight | 2088.8 | +3.8% | 1501 | 1485 | 0 | 0 | 14458.5 | 1565.1 | 287.6 | 4 / 120 |
| Shared pool | 1985.3 | -1.4% | 1501 | 1485 | 0 | 0 | 14458.5 | 1531.9 | 319.2 | 0 / 120 |
| Reduced diagnostics | 1967.1 | -2.3% | 1501 | 1485 | 0 | 0 | 14458.5 | 1514.2 | 319.6 | 0 / 120 |
| All four | 1746.7 | -13.2% | 663 | 647 | 0 | 838 | 8687.5 | 1300.1 | 334.4 | 0 / 120 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 1993.0–2063.0 | 1138.8 | 412.9 | 136.8 | 158.4 | 0.000 |
| 16 MiB cache | 1736.7–2380.0 | 1085.3 | 238.7 | 144.8 | 183.6 | 8.537 |
| Singleflight | 1976.7–2389.6 | 1139.4 | 425.7 | 132.3 | 155.3 | 0.000 |
| Shared pool | 1947.3–2057.1 | 1115.2 | 416.7 | 135.9 | 182.7 | 0.000 |
| Reduced diagnostics | 1919.8–1993.5 | 1119.3 | 399.8 | 132.5 | 191.1 | 0.000 |
| All four | 1723.0–1795.0 | 1072.6 | 225.0 | 142.7 | 192.3 | 8.537 |

### Serial, repeat

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 2024.0 | +0.0% | 1499 | 1485 | 0 | 0 | 14418.3 | 1559.0 | 295.9 | 0 / 120 |
| 16 MiB cache | 1473.7 | -27.2% | 14 | 0 | 0 | 1485 | 1.3 | 1063.6 | 351.8 | 0 / 116 |
| Singleflight | 2010.8 | -0.6% | 1499 | 1485 | 0 | 0 | 14418.3 | 1560.3 | 300.1 | 0 / 120 |
| Shared pool | 2010.8 | -0.7% | 1499 | 1485 | 0 | 0 | 14418.3 | 1530.4 | 326.1 | 0 / 120 |
| Reduced diagnostics | 1967.3 | -2.8% | 1499 | 1485 | 0 | 0 | 14418.3 | 1497.2 | 333.2 | 0 / 120 |
| All four | 1488.4 | -26.5% | 14 | 0 | 0 | 1485 | 1.3 | 1076.6 | 366.2 | 0 / 116 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 1924.0–2250.3 | 1139.7 | 419.3 | 148.1 | 155.3 | 0.000 |
| 16 MiB cache | 1454.9–1479.7 | 1011.9 | 49.8 | 168.1 | 183.7 | 8.537 |
| Singleflight | 1983.7–2036.5 | 1140.1 | 420.2 | 142.4 | 156.0 | 0.000 |
| Shared pool | 1942.2–2400.6 | 1127.0 | 403.3 | 143.4 | 182.7 | 0.000 |
| Reduced diagnostics | 1922.2–1976.0 | 1110.0 | 399.9 | 144.4 | 191.1 | 0.000 |
| All four | 1460.0–1541.5 | 1030.4 | 49.7 | 173.9 | 192.3 | 8.537 |

### Eight simultaneous clients, first

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 759.7 | +0.0% | 2538 | 2528 | 0 | 0 | 21848.7 | 3805.9 | 431.0 | 0 / 68 |
| 16 MiB cache | 1037.2 | +36.5% | 1675 | 1659 | 0 | 869 | 14150.3 | 5265.5 | 447.2 | 0 / 68 |
| Singleflight | 741.6 | -2.4% | 2061 | 2051 | 477 | 0 | 18377.5 | 3515.1 | 414.8 | 0 / 64 |
| Shared pool | 725.3 | -4.5% | 2540 | 2528 | 0 | 0 | 21888.9 | 3723.4 | 429.6 | 0 / 68 |
| Reduced diagnostics | 871.8 | +14.8% | 2540 | 2528 | 0 | 0 | 21888.9 | 3923.2 | 442.5 | 0 / 68 |
| All four | 1381.9 | +81.9% | 326 | 316 | 1262 | 950 | 2766.9 | 5968.4 | 434.5 | 0 / 68 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 755.0–768.0 | 2755.0 | 1050.8 | 258.5 | 172.5 | 0.000 |
| 16 MiB cache | 858.7–1264.3 | 4581.5 | 744.9 | 254.5 | 192.7 | 2.708 |
| Singleflight | 696.0–749.1 | 2544.6 | 968.7 | 255.4 | 156.6 | 0.000 |
| Shared pool | 723.4–892.9 | 2694.1 | 1058.8 | 256.0 | 174.7 | 0.000 |
| Reduced diagnostics | 731.3–880.1 | 2827.5 | 1085.2 | 259.1 | 183.4 | 0.000 |
| All four | 1277.8–1638.3 | 5747.0 | 216.3 | 242.6 | 192.4 | 2.708 |

### Eight simultaneous clients, repeat

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 725.3 | +0.0% | 2536 | 2528 | 0 | 0 | 21808.5 | 3738.2 | 478.1 | 0 / 68 |
| 16 MiB cache | 474.7 | -34.6% | 8 | 0 | 0 | 2528 | 0.8 | 2203.8 | 491.3 | 0 / 64 |
| Singleflight | 702.6 | -3.1% | 1762 | 1754 | 774 | 0 | 16072.4 | 3394.5 | 477.8 | 0 / 68 |
| Shared pool | 773.3 | +6.6% | 2536 | 2528 | 0 | 0 | 21808.5 | 3819.0 | 456.9 | 0 / 68 |
| Reduced diagnostics | 719.4 | -0.8% | 2536 | 2528 | 0 | 0 | 21808.5 | 3681.9 | 488.0 | 0 / 68 |
| All four | 470.7 | -35.1% | 8 | 0 | 0 | 2528 | 0.8 | 2149.0 | 490.6 | 0 / 64 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 717.6–813.3 | 2762.5 | 1039.9 | 295.6 | 182.5 | 0.000 |
| 16 MiB cache | 474.3–510.6 | 2160.5 | 45.2 | 298.4 | 192.9 | 2.708 |
| Singleflight | 652.7–888.4 | 2485.4 | 909.1 | 317.4 | 156.5 | 0.000 |
| Shared pool | 705.2–1011.6 | 2761.0 | 1058.0 | 292.8 | 162.4 | 0.000 |
| Reduced diagnostics | 703.4–731.3 | 2605.9 | 1075.9 | 305.1 | 182.8 | 0.000 |
| All four | 464.0–482.8 | 2106.8 | 43.7 | 299.2 | 191.5 | 2.708 |


## 32 objects

### Serial, first

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 85.3 | +0.0% | 35 | 32 | 0 | 0 | 27.7 | 65.0 | 157.5 | 0 / 12 |
| 16 MiB cache | 79.9 | -6.3% | 35 | 32 | 0 | 0 | 27.7 | 62.8 | 164.1 | 0 / 8 |
| Singleflight | 81.1 | -4.9% | 35 | 32 | 0 | 0 | 27.7 | 66.3 | 159.9 | 0 / 8 |
| Shared pool | 87.2 | +2.2% | 35 | 32 | 0 | 0 | 27.7 | 68.6 | 160.4 | 0 / 8 |
| Reduced diagnostics | 78.9 | -7.4% | 35 | 32 | 0 | 0 | 27.7 | 68.1 | 170.4 | 0 / 8 |
| All four | 78.9 | -7.4% | 35 | 32 | 0 | 0 | 27.7 | 63.6 | 174.1 | 0 / 8 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 84.6–103.4 | 36.2 | 28.7 | 13.2 | 144.3 | 0.000 |
| 16 MiB cache | 79.3–81.7 | 38.9 | 23.9 | 13.2 | 150.5 | 0.023 |
| Singleflight | 65.8–81.1 | 40.6 | 25.7 | 13.3 | 146.4 | 0.000 |
| Shared pool | 73.8–99.8 | 41.0 | 27.7 | 13.5 | 147.0 | 0.000 |
| Reduced diagnostics | 76.1–84.5 | 39.9 | 27.6 | 13.1 | 157.2 | 0.000 |
| All four | 75.9–143.0 | 37.7 | 26.1 | 13.5 | 160.5 | 0.023 |

### Serial, repeat

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 36.9 | +0.0% | 33 | 32 | 0 | 0 | 18.8 | 17.0 | 158.0 | 0 / 8 |
| 16 MiB cache | 34.9 | -5.3% | 1 | 0 | 0 | 32 | 0.1 | 8.6 | 163.9 | 0 / 8 |
| Singleflight | 33.7 | -8.5% | 33 | 32 | 0 | 0 | 18.8 | 14.3 | 160.0 | 0 / 8 |
| Shared pool | 37.0 | +0.4% | 33 | 32 | 0 | 0 | 18.8 | 13.2 | 160.9 | 0 / 8 |
| Reduced diagnostics | 35.4 | -4.0% | 33 | 32 | 0 | 0 | 18.8 | 14.8 | 170.7 | 0 / 8 |
| All four | 55.1 | +49.5% | 1 | 0 | 0 | 32 | 0.1 | 7.7 | 174.2 | 0 / 8 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 35.3–51.2 | 7.2 | 9.8 | 13.6 | 144.4 | 0.000 |
| 16 MiB cache | 31.4–35.1 | 4.4 | 4.0 | 13.3 | 150.5 | 0.023 |
| Singleflight | 33.2–37.1 | 7.3 | 7.0 | 13.6 | 146.4 | 0.000 |
| Shared pool | 33.5–37.2 | 6.2 | 7.0 | 14.0 | 147.0 | 0.000 |
| Reduced diagnostics | 34.0–36.1 | 7.7 | 7.3 | 13.5 | 157.2 | 0.000 |
| All four | 32.1–108.0 | 4.2 | 4.0 | 13.7 | 160.5 | 0.023 |

### Eight simultaneous clients, first

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 355.2 | +0.0% | 266 | 256 | 0 | 0 | 159.3 | 369.4 | 177.2 | 0 / 64 |
| 16 MiB cache | 341.7 | -3.8% | 172 | 160 | 0 | 96 | 112.2 | 336.1 | 179.8 | 0 / 68 |
| Singleflight | 203.5 | -42.7% | 86 | 76 | 180 | 0 | 56.6 | 171.9 | 167.0 | 0 / 64 |
| Shared pool | 202.4 | -43.0% | 266 | 256 | 0 | 0 | 159.3 | 155.3 | 164.7 | 0 / 64 |
| Reduced diagnostics | 381.3 | +7.3% | 268 | 256 | 0 | 0 | 168.2 | 395.9 | 187.1 | 0 / 68 |
| All four | 193.3 | -45.6% | 42 | 32 | 29 | 195 | 28.4 | 124.0 | 176.7 | 0 / 64 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 349.9–355.5 | 213.9 | 158.3 | 27.6 | 148.8 | 0.000 |
| 16 MiB cache | 219.1–362.7 | 193.3 | 142.7 | 25.6 | 153.0 | 0.023 |
| Singleflight | 202.0–219.3 | 93.2 | 78.7 | 19.3 | 146.6 | 0.000 |
| Shared pool | 185.6–220.7 | 62.3 | 93.0 | 17.6 | 147.1 | 0.000 |
| Reduced diagnostics | 356.5–579.0 | 218.6 | 171.2 | 27.9 | 159.8 | 0.000 |
| All four | 180.8–214.5 | 49.8 | 74.3 | 15.5 | 160.9 | 0.023 |

### Eight simultaneous clients, repeat

| Mode | Wall ms | Change | GET | RDF GET | Joined | Hit | KiB in | CPU ms | RSS MiB | Disk read / written KiB |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Baseline | 183.8 | +0.0% | 264 | 256 | 0 | 0 | 150.3 | 136.9 | 179.2 | 0 / 64 |
| 16 MiB cache | 190.7 | +3.7% | 8 | 0 | 0 | 256 | 0.8 | 92.1 | 180.1 | 0 / 68 |
| Singleflight | 171.8 | -6.6% | 200 | 192 | 64 | 0 | 112.9 | 133.0 | 169.0 | 0 / 64 |
| Shared pool | 179.8 | -2.2% | 264 | 256 | 0 | 0 | 150.3 | 131.5 | 165.3 | 0 / 64 |
| Reduced diagnostics | 202.6 | +10.2% | 264 | 256 | 0 | 0 | 150.3 | 137.3 | 189.5 | 0 / 64 |
| All four | 175.5 | -4.5% | 8 | 0 | 0 | 256 | 0.8 | 84.8 | 177.0 | 0 / 64 |

| Mode | Wall range, ms | s3graph CPU, ms | RustFS CPU, ms | s3graph RSS, MiB | RustFS RSS, MiB | Retained MiB |
|---|---:|---:|---:|---:|---:|---:|
| Baseline | 169.4–190.6 | 61.3 | 75.2 | 28.9 | 150.3 | 0.000 |
| 16 MiB cache | 184.4–191.5 | 36.8 | 49.9 | 25.1 | 153.8 | 0.023 |
| Singleflight | 165.0–172.2 | 62.3 | 74.3 | 21.3 | 147.0 | 0.000 |
| Shared pool | 172.8–192.7 | 44.5 | 84.4 | 18.2 | 147.2 | 0.000 |
| Reduced diagnostics | 174.5–536.9 | 62.0 | 75.3 | 28.8 | 160.5 | 0.000 |
| All four | 169.6–183.6 | 25.4 | 58.1 | 15.6 | 161.1 | 0.023 |
