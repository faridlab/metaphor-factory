# Semantic search next to exact search for choosing code context

Status: measured 2027-01-02. Nothing here is wired into runs.

**Result: add vector search as a second step after exact search, with the small general model. The
642 MB code model is not worth it: on these questions it did not beat the 87 MB one.**

## Question

Factory picks the files a task needs by exact matching (words, names, history). Would a local
embedding model find files that exact search misses, and is the index worth keeping?

## Method

- **Questions.** 30 answerable questions, each written from a finished change on the main branch of
  four public repositories and phrased as someone would ask before knowing the file
  ([questions.json](questions.json)). 22 concern the largest project, 8 the three others. Each names
  the acceptable source files at a pinned revision. By wording: 8 keep the code's own words, 9 keep
  one key word, 13 are paraphrases with none of the file's key identifiers. Two more questions ask,
  inside one project, for something that lives in another; they test the permission limit.
- **Corpus.** The tracked files of the four projects at the pinned revisions: 1,251 files, 13.9 MB.
  Lock files and files over 256 KB are left out.
- **A hit** is any expected file among the first 1, 5 or 10 files a method returns.
- **Machine.** Apple M5 Pro, 18 cores, 48 GB, busy with other builds during the run. Everything ran
  locally; no code left the machine.

| Method | What it is |
|---|---|
| `rg-count` | ripgrep, one case-insensitive literal search per term; files ordered by distinct terms, then matching lines |
| `rg-rare` | the same searches; files ordered by the summed rarity of the terms they hold |
| `rg-rare-code` | `rg-rare` without Markdown pages and `docs/` |
| `factory` | `metaphor-factory context explain` (version 0.3.1, no provider): files whose content is included first, then the paths that are only listed |
| `dit-where` | `dit code where <terms>`: names and paths in the code map. Covers one project, so 22 questions |
| `minilm-code` | vectors of 1,200-character pieces, `sentence-transformers/all-MiniLM-L6-v2` (87 MB, Apache-2.0, 256 tokens), without Markdown and `docs/` |
| `jina-code` | the same pieces of source files only, `jinaai/jina-embeddings-v2-base-code` (642 MB ONNX, Apache-2.0, 512 tokens used), onnxruntime on the CPU |

The search terms come from the question by a fixed rule written at the top of
[measure.py](measure.py): lower-case, runs of letters and digits, a stop list, plurals made singular.
Vectors are kept in SQLite with a project column; a file's score is its best piece.

## Results

| Method | Top 1 | Top 5 | Top 10 | Median time per question | Median text returned |
|---|---|---|---|---|---|
| `rg-count` | 1 | 9 | 18 | 0.25 s | 145 KB |
| `rg-rare` | 1 | 14 | 22 | 0.25 s | 120 KB |
| `rg-rare-code` | 6 | 19 | 25 | 0.25 s | 80 KB |
| `factory` | 8 | 16 | 20 | 1.4 s | 66 KB (the whole prompt) |
| `dit-where` (of 22) | 2 | 6 | 11 | 0.18 s | 1.5 KB |
| `minilm` (all files) | 7 | 16 | 20 | 0.02 s | 12 KB |
| `minilm-code` | 15 | 21 | 24 | 0.02 s | 12 KB |
| `jina-code` | 12 | 22 | 26 | 0.12 s | 12 KB |

Out of 30 unless stated. Text returned is the matching lines of ten files for ripgrep and the best
piece of each of ten files for vectors.

Top 5 by wording:

| Method | Same words (8) | One key word (9) | Paraphrase (13) |
|---|---|---|---|
| `rg-rare-code` | 6 | 5 | 8 |
| `factory` | 2 | 6 | 8 |
| `minilm-code` | 7 | 8 | 6 |
| `jina-code` | 8 | 5 | 9 |

Exact and vector search together:

| Pair | In the top 5 of either | In the top 10 of either | One merged list of 5 | One merged list of 10 |
|---|---|---|---|---|
| `rg-rare-code` + `minilm-code` | 25 | 28 | 22 | 27 |
| `rg-rare-code` + `jina-code` | 25 | 28 | 24 | 25 |
| `factory` + `minilm-code` | 25 | 28 | 23 | 25 |
| `factory` + `jina-code` | 25 | 29 | 25 | 25 |

The merged list alternates the two methods. One question (weakened tests holding approval) was found
by none of ripgrep and the two models; only the code map found it.

### The two models, question by question

Place of the first expected file, small model / code model; `-` is outside the top 10.

| | | | | | |
|---|---|---|---|---|---|
| F01 1/1 | F02 1/1 | F03 1/3 | F04 -/6 | F05 -/6 | F06 10/- |
| F07 1/1 | F08 1/2 | F09 -/- | F10 10/3 | F11 1/1 | F12 5/9 |
| F13 9/2 | F14 5/2 | F15 1/- | F16 -/1 | F17 1/2 | F18 -/1 |
| F19 2/- | F20 -/5 | F21 5/1 | F22 1/3 | C01 1/1 | C02 1/1 |
| C03 1/2 | S01 1/1 | S02 4/7 | S03 1/1 | G01 2/5 | G02 1/1 |

The code model placed the file higher for 9 questions, lower for 11, the same for 10 (two-sided sign
test p = 0.82). Top 1: it gained 3 and lost 6. Top 5: gained 5, lost 4. Top 10: gained 5, lost 3.
None of these differences can be told from chance with 30 questions. The one pattern worth noting is
that the code model did better on paraphrases (9 against 6 of 13 in the top 5) and worse on questions
with one key word (5 against 8 of 9).

### Cost

| | Small model | Code model |
|---|---|---|
| Model file | 87 MB | 642 MB |
| Index size | 24 MB (11,522 pieces, all files) | 43 MB (10,409 pieces, source only) |
| First build | 11 min (six processes, a slow numpy-only reference implementation) | 42 min (three processes of three threads) |
| Typical commit (7 files, 202 pieces) | about 11 s | about 49 s |
| Large commit (90th percentile, 559 pieces) | about 31 s | about 2 min 17 s |
| Query (on the busy machine) | 20 ms | 120 ms |

The commit figures come from the last 146 commits that touch indexed code: every piece of a changed
file is embedded again. The CoreML provider of the same onnxruntime was far slower than the CPU for
the code model (285 s against 17 s for 48 pieces), so the CPU was used. The small model would build
faster in a real runtime; it was not measured there.

## Where exact search fails

1. **Documentation outranks source.** With all files searched, the README and `docs/` pages take the
   first places, because they use the plain words of the question. Leaving Markdown out moved ripgrep
   from 14 to 19 in the top 5 and the small model from 16 to 21.
2. **The first place is rarely right** (1 to 8 of 30). Test files and large hub files hold most terms.
3. **Ripgrep returns much text**: 80 to 145 KB for ten files against 12 KB of best pieces.
4. **Two questions no exact method found in the top 10**: which files go into the context, and the
   tree prepared for the reviewer. Both models found them.
5. **Factory's own selection is weakest when the question uses the code's own words** (2 of 8 in the
   top 5).

Vector search fails on other questions: it missed several paraphrases that exact search found. The
two kinds miss different questions, which is why the pair reaches 25 of 30 in the top 5.

## Permission limit

For both outside questions no method returned a file of the project that holds the answer. The limit
is structural: the exact tools are started on the permitted project only, and the vector query reads
only rows `where project = ?`.

No method returned an empty list. Each still offered ten unrelated files of the permitted project,
and the best vector score does not separate the cases (outside questions 0.45 and 0.52 with the code
model, answerable ones from 0.51). "Returns nothing at all" would need an explicit rule.

## Recommendation

**Add as a second step; do not replace.**

- Keep exact search first. It needs no index and finds questions that both models miss.
- A vector step finds the right file first about twice as often (12 to 15 against 6 to 8 of 30) with
  a sixth of the text, and together with exact search reaches 25 of 30 in the top 5.
- Use the small general model. The code model costs seven times the disk, about four times the
  indexing time and several times the query time, and its result is not distinguishable from the small
  model's on this set.
- Two changes are worth making whatever is decided about vectors: rank source files ahead of Markdown
  pages when a task asks where code is, and look at why Factory's selection misses questions that
  use the code's own words.

## Limits

- 30 questions by one author, written from commit subjects; the wording labels are a judgement.
- The expected files are those the change touched most; another file can be a fair answer.
- The code model saw 512 tokens a piece, the small one 256; pieces average about 310 tokens.
- No reranking, no hybrid scoring, and one piece size were tried.
- The Factory binary was a local build of 0.3.1, not a build of the exact pinned revision.

## Repeat

```sh
cp local.example.json local.json   # fill in the paths of local clones and tools
python3 measure.py                 # writes results.json
```

`measure.py` needs only the Python standard library, Git and ripgrep. The vector legs
([embed_minilm.py](embed_minilm.py), [embed_onnx.py](embed_onnx.py)) are optional and need numpy,
tokenizers and, for the ONNX model, onnxruntime; the model files must already be on the machine.
Nothing is downloaded by the scripts. The numbers above are in [results.json](results.json).
