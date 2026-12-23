# Results on NIST's public test images

NIST, the US standards institute, publishes disk images whose contents are known. `tests/nist-images.sh` runs DiskWitness on them and compares every recovered byte.

**This is a test we run ourselves. NIST has not reviewed or certified DiskWitness.**

The automated check fails when a result gets worse than the one recorded. A pass does not mean that everything was recovered: read the numbers below, taken on 23 December 2026.

## Deleted files

"Still whole" means none of the file's contents had been overwritten, so a perfect tool could return it. The number is NIST's own where NIST gives one. A few files that came back exactly are not in NIST's number, which is why NTFS shows more returned than whole.

| Filesystem | Deleted | Still whole | Returned exactly | Rated good, but wrong | Returned damaged, and said so |
|---|---|---|---|---|---|
| FAT | 3,768 | 1,989 | 1,722 | 131 | 232 |
| exFAT | 1,255 | 662 | 661 | 13 | 19 |
| NTFS | 1,273 | 666 | 669 | 12 | 23 |
| ext2/3/4 | 3,737 | 2,103 | 418 | 26 | 423 |
| HFS+ | 52 | 52 | 26 | 0 | 0 |
| **All** | **10,085** | **5,472** | **3,496** | **182** | **697** |

- "Rated good, but wrong" is the most serious column: the app showed a file as in good or excellent condition and its contents were not right. Open important files before you rely on them.
- On ext2/3/4 most files cannot be returned: Linux wipes the block list when it deletes a file, and only what is left in the journal helps.
- Files that were not deleted: 8,595 of 8,599 were listed with the right contents.

## Finding files by content (deep scan)

Only a file that lies in one piece can be found this way.

| Images | In one piece | Returned exactly | Wrong length | Other finds |
|---|---|---|---|---|
| Level 0 | 30 | 16 | 5 | 1 |
| Level 1 | 30 | 16 | 5 | 1 |
| Level 2 | 0 | 0 | 0 | 14 |
| Level 3 | 0 | 0 | 0 | 6 |
| Level 4 | 16 | 7 | 3 | 9 |
| Level 5 | 0 | 0 | 0 | 12 |
| Pictures only | 230 | 189 | 0 | 25 |
| **All** | **306** | **228** | **13** | **68** |

- No audio file came back with exactly the right length.
- On one image the pictures do not start at the beginning of a sector. None of its 40 were found.

## Searching for words

- English text and Russian text in UTF-8: every place was found.
- Russian text in UTF-16 with the high byte first: none of 4 places was found. In the Russian "tea room" test, none of 8 headings was found.
- Words inside archives: found in 7 of 18 kinds of container, and in 5 of 15 when the containers were inside each other.
- The E01 evidence image opened and its stored hash matched.

## Run it yourself

Needs Linux, and downloads the images from NIST:

```
cargo build --release -p diskwitness
tests/nist-images.sh recovery   # or: carving, search
```
