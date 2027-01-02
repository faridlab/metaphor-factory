#!/usr/bin/env python3
"""Optional semantic-search leg of the search study.

Runs a BERT-style sentence model (all-MiniLM-L6-v2 layout) from a local
safetensors file with numpy only, keeps the vectors in one SQLite file with a
project column, and answers each question from the rows of the permitted
project only. Nothing is downloaded and nothing is sent anywhere.

Needs numpy and tokenizers to be importable; measure.py adds the directories
named in the local configuration to the import path before it starts this file.

  embed_minilm.py <model_dir or settings.json> <index.sqlite> <questions.json> <corpus.json> <out.json>

corpus.json maps a project name to {"dir": <extracted tree>, "revision": <sha>}.
"""
import json
import multiprocessing
import os
import sqlite3
import struct
import sys
import time

import numpy as np
from tokenizers import Tokenizer

MAX_TOKENS = 256
CHUNK_CHARS = 1200
BATCH = 32
WORKERS = 6
RETURNED = 30
MAX_FILE = 256 * 1024
SKIP_NAMES = {"Cargo.lock", "package-lock.json", "pnpm-lock.yaml", "yarn.lock"}


def load_weights(path):
    with open(path, "rb") as handle:
        size = struct.unpack("<Q", handle.read(8))[0]
        header = json.loads(handle.read(size))
        data = handle.read()
    weights = {}
    for name, spec in header.items():
        if name == "__metadata__" or spec["dtype"] != "F32":
            continue
        start, end = spec["data_offsets"]
        weights[name] = np.frombuffer(data[start:end], dtype="<f4").reshape(spec["shape"])
    return weights


def layer_norm(x, weight, bias):
    mean = x.mean(-1, keepdims=True)
    var = ((x - mean) ** 2).mean(-1, keepdims=True)
    return (x - mean) / np.sqrt(var + 1e-12) * weight + bias


def erf(x):
    # Abramowitz and Stegun 7.1.26, good to 1.5e-7: enough for GELU.
    sign = np.sign(x)
    x = np.abs(x)
    t = np.float32(1.0) / (np.float32(1.0) + np.float32(0.3275911) * x)
    poly = ((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t + 0.254829592
    return sign * (1.0 - poly * t * np.exp(-x * x))


class Model:
    def __init__(self, model_dir):
        self.w = load_weights(os.path.join(model_dir, "model.safetensors"))
        self.tok = Tokenizer.from_file(os.path.join(model_dir, "tokenizer.json"))
        self.tok.enable_truncation(max_length=MAX_TOKENS)
        self.tok.no_padding()
        # Transposed once, so every dense layer is one plain matrix product.
        self.t = {k[: -len(".weight")]: np.ascontiguousarray(v.T) for k, v in self.w.items() if k.endswith("dense.weight") or ".self." in k and k.endswith(".weight")}
        self.layers = 1 + max(int(k.split(".")[2]) for k in self.w if k.startswith("encoder.layer."))
        self.heads = 12

    def embed(self, texts):
        encoded = [self.tok.encode(text).ids for text in texts]
        width = max(len(ids) for ids in encoded)
        ids = np.zeros((len(encoded), width), dtype=np.int64)
        mask = np.zeros((len(encoded), width), dtype=np.float32)
        for row, item in enumerate(encoded):
            ids[row, : len(item)] = item
            mask[row, : len(item)] = 1.0
        w = self.w
        x = (
            w["embeddings.word_embeddings.weight"][ids]
            + w["embeddings.position_embeddings.weight"][:width][None]
            + w["embeddings.token_type_embeddings.weight"][0][None, None]
        )
        x = layer_norm(x, w["embeddings.LayerNorm.weight"], w["embeddings.LayerNorm.bias"])
        bias = ((1.0 - mask)[:, None, None, :] * -1e9).astype(np.float32)

        def dense(value, name):
            flat = value.reshape(-1, value.shape[-1]) @ self.t[name] + w[name + ".bias"]
            return flat.reshape(value.shape[:-1] + (flat.shape[-1],))

        batch, _, dim = x.shape
        head_dim = dim // self.heads
        for index in range(self.layers):
            p = f"encoder.layer.{index}."

            def split(name):
                y = dense(x, p + f"attention.self.{name}")
                return y.reshape(batch, width, self.heads, head_dim).transpose(0, 2, 1, 3)

            # Contiguous operands let the batched products use the fast matrix routine.
            q, v = np.ascontiguousarray(split("query")), np.ascontiguousarray(split("value"))
            k = np.ascontiguousarray(split("key").transpose(0, 1, 3, 2))
            scores = q @ k / np.float32(np.sqrt(head_dim)) + bias
            scores = scores - scores.max(-1, keepdims=True)
            probs = np.exp(scores)
            probs /= probs.sum(-1, keepdims=True)
            ctx = (probs @ v).transpose(0, 2, 1, 3).reshape(batch, width, dim)
            ctx = dense(np.ascontiguousarray(ctx), p + "attention.output.dense")
            x = layer_norm(ctx + x, w[p + "attention.output.LayerNorm.weight"], w[p + "attention.output.LayerNorm.bias"])
            h = dense(x, p + "intermediate.dense")
            h = 0.5 * h * (1.0 + erf(h / np.sqrt(2.0)))
            h = dense(h, p + "output.dense")
            x = layer_norm(h + x, w[p + "output.LayerNorm.weight"], w[p + "output.LayerNorm.bias"])
        pooled = (x * mask[:, :, None]).sum(1) / mask.sum(1, keepdims=True)
        pooled /= np.linalg.norm(pooled, axis=1, keepdims=True)
        return pooled.astype(np.float32)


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


WORKER = {}


def start_worker(model_dir):
    WORKER["model"] = Model(model_dir)


def embed_batch(texts):
    return WORKER["model"].embed(texts)


def build(pool, db, project, spec):
    done = db.execute(
        "select count(*) from chunks where project=? and revision=?", (project, spec["revision"])
    ).fetchone()[0]
    if done:
        return {"chunks": done, "seconds": 0.0, "reused": True}
    started = time.time()
    db.execute("delete from chunks where project=?", (project,))
    pending = []
    for path, text in files(spec["dir"]):
        for first, last, body in chunks(text):
            pending.append((path, first, last, body))
    # Similar lengths in one batch keep the padding small.
    pending.sort(key=lambda item: len(item[3]))
    parts = [pending[offset : offset + BATCH] for offset in range(0, len(pending), BATCH)]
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
    return {"chunks": len(pending), "seconds": round(time.time() - started, 1), "reused": False}


def main():
    model_dir, index, questions_file, corpus_file, out = sys.argv[1:6]
    if os.path.isfile(model_dir):
        with open(model_dir) as handle:
            model_dir = json.load(handle)["model_dir"]
    started = time.time()
    model = Model(model_dir)
    load_seconds = time.time() - started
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
    # Indexing is the slow part; a few worker processes share it. Queries use one model.
    with multiprocessing.Pool(WORKERS, start_worker, (model_dir,)) as pool:
        index_report = {project: build(pool, db, project, spec) for project, spec in corpus.items()}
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
