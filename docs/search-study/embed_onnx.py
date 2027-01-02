#!/usr/bin/env python3
"""Vector-search leg of the search study for a model in ONNX form.

Embeds pieces of the source files with onnxruntime, keeps the vectors in one
SQLite file with a project column, and answers each question from the rows of
the permitted project only. Nothing is downloaded and nothing is sent anywhere.

Needs numpy, tokenizers and onnxruntime to be importable.

  embed_onnx.py <settings.json> <index.sqlite> <questions.json> <corpus.json> <out.json>

settings.json:
  {"model_dir": "<folder with onnx/model.onnx and tokenizer.json>",
   "code_only": true,      leave out Markdown pages and the docs folder
   "max_tokens": 512, "batch": 4, "workers": 3, "threads": 3}
corpus.json maps a project name to {"dir": <extracted tree>, "revision": <sha>}.

Indexing can be stopped and started again: pieces already stored are kept.
"""
import json
import multiprocessing
import os
import sqlite3
import sys
import time

import numpy as np
import onnxruntime
from tokenizers import Tokenizer

CHUNK_CHARS = 1200
MAX_FILE = 256 * 1024
SKIP_NAMES = {"Cargo.lock", "package-lock.json", "pnpm-lock.yaml", "yarn.lock"}
RETURNED = 30
WORKER = {}


def is_code(path):
    return not path.endswith(".md") and not path.startswith("docs/")


def chunks(text):
    """Pieces of whole lines, about CHUNK_CHARS each, with their line ranges."""
    start, size, lines = 1, 0, []
    for number, line in enumerate(text.splitlines(), 1):
        lines.append(line)
        size += len(line) + 1
        if size >= CHUNK_CHARS:
            yield start, number, "\n".join(lines)
            start, size, lines = number + 1, 0, []
    if lines:
        yield start, start + len(lines) - 1, "\n".join(lines)


def files(root):
    for folder, _, names in os.walk(root):
        for name in sorted(names):
            path = os.path.join(folder, name)
            if name in SKIP_NAMES or os.path.getsize(path) > MAX_FILE:
                continue
            try:
                with open(path, encoding="utf-8") as handle:
                    yield os.path.relpath(path, root), handle.read()
            except (UnicodeDecodeError, OSError):
                continue


class Model:
    def __init__(self, settings):
        folder = settings["model_dir"]
        options = onnxruntime.SessionOptions()
        options.intra_op_num_threads = settings.get("threads", 3)
        options.log_severity_level = 3
        self.session = onnxruntime.InferenceSession(
            os.path.join(folder, "onnx", "model.onnx"), options, providers=["CPUExecutionProvider"]
        )
        self.inputs = {item.name for item in self.session.get_inputs()}
        self.tok = Tokenizer.from_file(os.path.join(folder, "tokenizer.json"))
        self.tok.enable_truncation(max_length=settings.get("max_tokens", 512))
        self.tok.no_padding()

    def embed(self, texts):
        encoded = [self.tok.encode(text).ids for text in texts]
        width = max(len(ids) for ids in encoded)
        ids = np.zeros((len(encoded), width), dtype=np.int64)
        mask = np.zeros((len(encoded), width), dtype=np.int64)
        for row, item in enumerate(encoded):
            ids[row, : len(item)] = item
            mask[row, : len(item)] = 1
        feed = {"input_ids": ids, "attention_mask": mask}
        if "token_type_ids" in self.inputs:
            feed["token_type_ids"] = np.zeros_like(ids)
        hidden = self.session.run(None, feed)[0]
        weights = mask[:, :, None].astype(np.float32)
        pooled = (hidden * weights).sum(1) / weights.sum(1)
        pooled /= np.linalg.norm(pooled, axis=1, keepdims=True)
        return pooled.astype(np.float32)


def start_worker(settings):
    WORKER["model"] = Model(settings)


def embed_batch(texts):
    return WORKER["model"].embed(texts)


def build(pool, db, project, spec, settings):
    started = time.time()
    db.execute("delete from chunks where project=? and revision<>?", (project, spec["revision"]))
    stored = set(db.execute("select path, first_line from chunks where project=?", (project,)))
    pending = []
    total = 0
    for path, text in files(spec["dir"]):
        if settings.get("code_only") and not is_code(path):
            continue
        for first, last, body in chunks(text):
            total += 1
            if (path, first) not in stored:
                pending.append((path, first, last, body))
    # Similar lengths in one batch keep the padding small; the order is fixed.
    pending.sort(key=lambda item: (len(item[3]), item[0], item[1]))
    size = settings.get("batch", 4)
    parts = [pending[offset : offset + size] for offset in range(0, len(pending), size)]
    texts = [[f"{path}\n{body}" for path, _, _, body in part] for part in parts]
    for part, vectors in zip(parts, pool.imap(embed_batch, texts)):
        db.executemany(
            "insert into chunks values (?,?,?,?,?,?,?)",
            [
                (project, spec["revision"], path, first, last, len(body.encode()), vector.tobytes())
                for (path, first, last, body), vector in zip(part, vectors)
            ],
        )
        db.commit()
    return {"chunks": total, "embedded_now": len(pending), "seconds": round(time.time() - started, 1)}


def main():
    settings_file, index, questions_file, corpus_file, out = sys.argv[1:6]
    with open(settings_file) as handle:
        settings = json.load(handle)
    db = sqlite3.connect(index)
    db.execute(
        "create table if not exists chunks (project text, revision text, path text,"
        " first_line integer, last_line integer, bytes integer, vector blob)"
    )
    db.execute("create index if not exists chunks_project on chunks (project)")
    with open(corpus_file) as handle:
        corpus = json.load(handle)
    with open(questions_file) as handle:
        questions = json.load(handle)["questions"]
    with multiprocessing.Pool(settings.get("workers", 3), start_worker, (settings,)) as pool:
        index_report = {project: build(pool, db, project, spec, settings) for project, spec in corpus.items()}
    started = time.time()
    model = Model(settings)
    load_seconds = time.time() - started
    cache, answers = {}, {}
    for item in questions:
        project = item["permitted"]
        if project not in cache:
            # The permission limit is the WHERE clause: rows of other projects are never read.
            rows = db.execute(
                "select project, path, first_line, last_line, bytes, vector from chunks where project=?",
                (project,),
            ).fetchall()
            matrix = np.frombuffer(b"".join(row[5] for row in rows), dtype=np.float32).reshape(len(rows), -1)
            cache[project] = (rows, matrix)
        rows, matrix = cache[project]
        began = time.time()
        scores = matrix @ model.embed([item["question"]])[0]
        best = {}
        for position in np.argsort(-scores):
            row = rows[position]
            if row[1] not in best:
                best[row[1]] = (float(scores[position]), row)
                if len(best) == RETURNED:
                    break
        answers[item["id"]] = {
            "ranked": [path for path in best],
            "projects": sorted({row[0] for _, row in best.values()}),
            "scores": [round(score, 4) for score, _ in best.values()],
            "spans": [f"{row[1]}:{row[2]}-{row[3]}" for _, row in best.values()],
            "chunk_bytes": [row[4] for _, row in best.values()],
            "seconds": round(time.time() - began, 4),
        }
    with open(out, "w") as handle:
        json.dump(
            {
                "model_load_seconds": round(load_seconds, 2),
                "index": index_report,
                "index_bytes": os.path.getsize(index),
                "answers": answers,
            },
            handle,
            indent=1,
        )


if __name__ == "__main__":
    main()
