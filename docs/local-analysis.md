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
