import { createHash } from "node:crypto";
import { readdir, readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { availableParallelism } from "node:os";
import { join, resolve } from "node:path";
import { performance } from "node:perf_hooks";
import { isMainThread, parentPort, Worker, workerData } from "node:worker_threads";

async function loadCompiler(oxcProbe) {
  if (oxcProbe) {
    const { roundtrip } = createRequire(import.meta.url)(oxcProbe);
    return ({ code, id }) => {
      const result = JSON.parse(roundtrip(code, id));
      return { code: result.code, map: JSON.parse(result.map) };
    };
  }

  const { compileEmailModule, CompilationSession } = await import("../dist/index.mjs");
  const compilationSession = new CompilationSession();
  return ({ code, id }) => compileEmailModule(code, id, {
    compilationSession,
    tailwindConfig: {},
  });
}

if (isMainThread) {
  await benchmark();
} else if (workerData.benchmark) {
  parentPort.once("message", async (modules) => {
    try {
      parentPort.postMessage({ results: [await run(workerData.workers, modules, workerData.oxcProbe, 3)] });
    } catch (error) {
      parentPort.postMessage({ error });
    }
  });
} else {
  const compile = await loadCompiler(workerData.oxcProbe);
  parentPort.on("message", async (modules) => {
    try {
      const results = [];
      for (const module of modules) results.push(await compile(module));
      parentPort.postMessage({ results });
    } catch (error) {
      parentPort.postMessage({ error });
    }
  });
}

function compileBatch(worker, modules) {
  return new Promise((resolveBatch, rejectBatch) => {
    worker.once("exit", onExit);
    worker.once("error", onError);
    worker.once("message", onMessage);

    function cleanUp() {
      worker.off("exit", onExit);
      worker.off("error", onError);
      worker.off("message", onMessage);
    }

    function onExit(code) {
      onError(new Error(`Compiler worker exited before returning a result (code ${code})`));
    }

    function onError(error) {
      cleanUp();
      rejectBatch(error);
    }

    function onMessage({ results, error }) {
      cleanUp();
      if (error) rejectBatch(error);
      else resolveBatch(results);
    }

    worker.postMessage(modules);
  });
}

async function run(workers, modules, oxcProbe, warmRuns) {
  const started = performance.now();
  const pool = [];
  try {
    let compile;
    if (workers === 0) {
      const compileOne = await loadCompiler(oxcProbe);
      compile = async () => {
        const results = [];
        for (const module of modules) results.push(await compileOne(module));
        return results;
      };
    } else {
      const batches = Array.from({ length: workers }, () => []);
      for (const [index, module] of modules.entries()) batches[index % workers].push(module);
      for (let index = 0; index < workers; index++) {
        pool.push(new Worker(new URL(import.meta.url), { workerData: { oxcProbe } }));
      }
      compile = async () => {
        const results = await Promise.all(pool.map((worker, index) => compileBatch(worker, batches[index])));
        return modules.map((_, index) => results[index % workers][Math.floor(index / workers)]);
      };
    }

    const first = await compile();
    const cold = performance.now() - started;
    const digest = hash(first);
    const warm = [];
    for (let index = 0; index < warmRuns; index++) {
      const start = performance.now();
      const results = await compile();
      warm.push(performance.now() - start);
      if (hash(results) !== digest) throw new Error("Warm compiler output differs from the cold run");
    }
    return { cold, warm, digest };
  } finally {
    await Promise.all(pool.map((worker) => worker.terminate()));
  }
}

function hash(results) {
  return createHash("sha256").update(JSON.stringify(results)).digest("hex");
}

function median(times) {
  const sorted = [...times].sort((left, right) => left - right);
  return sorted[Math.floor(sorted.length / 2)].toFixed(1);
}

async function benchmark() {
  const oxcProbe = process.env.BENCH_OXC_PROBE && resolve(process.env.BENCH_OXC_PROBE);
  const fixtures = resolve(import.meta.dirname, "../test/fixtures/diverse");
  const files = (await readdir(fixtures)).filter((name) => name.endsWith(".email.tsx")).sort();
  const templates = await Promise.all(files.map(async (name) => ({
    id: join(fixtures, name),
    code: await readFile(join(fixtures, name), "utf8"),
  })));
  const counts = [templates.length, templates.length * 12];
  const concurrency = [0, ...[2, 4, 8].filter((size) => size <= availableParallelism() && size <= templates.length)];
  for (const count of counts) {
    const modules = Array.from({ length: count }, (_, index) => {
      const template = templates[index % templates.length];
      return { ...template, id: template.id.replace(/\.email\.tsx$/, `-${index}.email.tsx`) };
    });
    const measurements = new Map(concurrency.map((workers) => [workers, { cold: [], warm: [] }]));
    let expected;
    for (let attempt = 0; attempt < 3; attempt++) {
      const order = [...concurrency.slice(attempt), ...concurrency.slice(0, attempt)];
      for (const workers of order) {
        // A fresh isolate gives both direct and pooled paths a cold module cache.
        const child = new Worker(new URL(import.meta.url), { workerData: { oxcProbe, workers, benchmark: true } });
        const [{ cold, warm, digest }] = await compileBatch(child, modules).finally(() => child.terminate());
        expected ??= digest;
        if (digest !== expected) throw new Error("Compiler output differs across worker counts");
        const result = measurements.get(workers);
        result.cold.push(cold);
        result.warm.push(...warm);
      }
    }
    console.log(`${oxcProbe ? "Oxc frontend" : "Current compiler"}, ${count} modules`);
    console.table(concurrency.map((workers) => {
      const { cold, warm } = measurements.get(workers);
      return { workers, "cold ms": median(cold), "warm ms": median(warm) };
    }));
  }
}
