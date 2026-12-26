# Inspect local data and calculate with one variable

Use Python 3.11 or newer. Python source inspection uses the standard library. CSV needs NumPy. STL also needs trimesh and SciPy. Symbolic operations need SymPy. Choose interpreters with those packages already available. The programs make no network requests or installations.

```sh
python3 -I crates/lss-cli/src/local/inspect_data.py csv samples.csv temperature
python3 -I crates/lss-cli/src/local/inspect_data.py python sample.py
python3 -I crates/lss-cli/src/local/inspect_data.py stl part.stl --near 6 2 0
python3 -I crates/lss-cli/src/local/calculus.py diff 'sin(x**2)'
python3 -I crates/lss-cli/src/local/calculus.py integrate 'x**2 * sin(x)'
python3 -I crates/lss-cli/src/local/calculus.py series 'exp(x)'
python3 -I crates/lss-cli/src/local/calculus.py factor 'x**2 - 1'
python3 -I scripts/test_analysis.py
```

For separate environments, run the test with the inspection interpreter and pass the SymPy interpreter path as its only argument.

## Interpreting the results

File inspection returns a SHA-256 digest and a JSON result. Select a regular file up to 32 MiB. The final path component cannot be a symbolic link.

* CSV accepts up to a million rectangular UTF-8 records with a unique selected header. Supply at least two finite measurements of magnitude at most 10^100. Blank cells count as missing. A null robust score indicates zero scale or overflow. The least squares slope uses one-based record positions after the header, including gaps. A quoted newline stays in its record. Values 1, blank and 5 give slope 2. Up to 30 candidates exceed 3.5 times the scaled median absolute deviation from the median. Zero MAD uses the scaled interquartile range, then flags every deviation if both vanish.
* Python parses and compiles up to 2,000,000 bytes of UTF-8 source to check syntax and statement context without importing or executing it. Review the first 100 findings for syntax, mutable defaults, repeated definitions or statements after a jump. Lines and columns start at one. AST columns count UTF-8 bytes.
* STL accepts up to 400,000 triangles and coordinates of magnitude at most one billion. It merges exactly equal vertices, reports topology, and lists bounds for the 20 largest face-connected components and up to 20 problematic edges. Faces sharing an edge belong to the same component, even if more than two meet there. Optional `--near` returns a nearest point, distance and zero-based triangle index in file order. Distances use the file's units.

Expressions use real `x`, integers through 100000, parentheses, `+ - * /`, literal powers `**0` through `**10`, and single-argument `sin cos exp log sqrt`. Input is limited to 160 ASCII characters and 54 syntax tree nodes. Nested powers multiply a weight starting at one by their exponents (minimum one). Each function triples it. The maximum is 100. Series expand at zero through degree six. Integration differentiates the result and checks that the difference simplifies to zero. Check domains at singularities and add an independent constant on each interval.

Watchdogs allow 15 seconds for inspection and 10 for math. On Unix, a blocked native operation can prevent the normal JSON timeout response. The operating system then terminates the process with SIGALRM. On systems without SIGALRM, the timer waits until Python can run its callback. Linux also limits address space to 1536 MiB. Inspection JSON is capped at 16 KiB and each symbolic expression at 4096 characters. Invalid requests produce a short JSON error and exit status 2.

## Locate records and inspect stored samples

Use `ms local inspect` on one authorized regular file at a time. These modes keep the existing 32 MiB input limit, 15 second timeout, input SHA-256 and 16 KiB output limit. They never execute the file. Keep inputs, hashes and results private. Arguments may appear in process listings or shell history. Use public search terms only.

~~~sh
ms local inspect bytes sample.bin hex 4141
ms local inspect bytes sample.bin base64 QUE=
ms local inspect bytes sample.bin utf8 marker
ms local inspect asm example.s mov
ms local inspect fasta records.fa
ms local inspect fasta records.fa sample2
ms local inspect nifti volume.nii 3
ms local inspect dicom image.dcm 1
~~~

- Byte search returns zero-based offsets including overlaps. Supply UTF-8 text, compact hex or canonical padded standard Base64 for up to 1,024 bytes. It decodes the query only.
- Assembly matches a mnemonic at the start of a UTF-8 line after optional whitespace and a single optional label ending in a colon. Case is ignored. Inline block comments, macros, prefixes and disassembly listings can mislead it. It does no disassembly.
- FASTA reports a nucleotide record inventory or matches an exact case-sensitive first token after `>`. It accepts IUPAC nucleotide letters, with no gaps, comments or empty records. Only positions and lengths are returned. Line and record numbers start at one. Both text formats allow up to two million lines of at most 1 MiB each. All three location modes return the first 64 matches and `more`.
- Medical image inspection checks stored integer ranges and whether every stored value in one plane is identical. Select a one-based plane, default 1. Shape is rows, columns and count. No identifiers, pixels, scaling, orientation correction, windowing, clinical interpretation or diagnosis. Use de-identified research files and verify with the originating viewer.
- NIfTI accepts uncompressed single-file NIfTI-1 3D volumes in either byte order with signed or unsigned 8 or 16 bit samples, an aligned offset, a zero extension flag and no trailing data. Plane selects the third axis. See the [header fields](https://nifti.nimh.nih.gov/nifti-1/documentation/nifti1fields.html).
- DICOM requires optional pydicom (tested with 3.0.2). Use `LSS_LOCAL_PYTHON` to select an environment that already has it. Only a subset of [Part 10](https://dicom.nema.org/medical/dicom/current/output/chtml/part10/chapter_7.html) files works. Explicit VR Little Endian, MR, DX or CR, monochrome, full-width 8 or 16 bit integers, version 1 file metadata with required identifiers and matching image storage class, fewer than 10,000 ordered elements with defined lengths, pixel data last. Compressed images and partial-width samples fail. For a synthetic check run `python3 -I scripts/test_imaging.py target/debug/lss` with that environment.
