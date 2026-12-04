export async function invoke($, action, state, value, timeoutMs = 5000) {
  try {
    const argv = await programArgv($);
    if (!argv) return { error: "ReviewQ could not resolve the installed helper." };
    let stdin;
    if (action === "registration") {
      argv.push("claude-companion", state.id);
      // A link carries the proof: ReviewQ moves a session whose companion is live only for it.
      if (value) {
        argv.push("--target", value, "--proof-stdin");
        // Where Claude Code keeps this conversation, which it writes only with its first row.
        // Without it ReviewQ looks for the file itself.
        const info = await $.session.info().catch(() => undefined);
        if (info?.transcriptPath?.endsWith(`/${state.id}.jsonl`)) argv.push("--transcript", info.transcriptPath);
        stdin = JSON.stringify({ proof: state.proof });
      }
    } else {
      argv.push("claude-bridge", action, state.id);
      stdin = JSON.stringify(withProof(state, value));
    }
    const result = await $.process.run(argv, { stdin, timeoutMs, env: await $.process.hookEnv() });
    if (result.exitCode === 0 && !result.isStdoutTruncated) {
      return JSON.parse(result.stdout);
    }
    // The helper starts its failure line with `reviewq: `. The host already prints the command's
    // output under the command's name, and a tool result answers a ReviewQ tool, so the prefix
    // is dropped.
    return { error: result.stderr.trim().replace(/^reviewq: /, "").slice(0, 1024) || "ReviewQ is unavailable." };
  } catch {
    return { error: "ReviewQ is unavailable. Check the installed service and plugin." };
  }
}

// Waits for ReviewQ to answer the question at `address`, until `signal` aborts, which ends the
// helper. Nothing awaits between the check of `signal` and the listener on it, which never
// fires once added to a signal already aborted.
export async function waitForQuestion($, state, address, questions, signal) {
  const argv = await programArgv($);
  const env = argv && await $.process.hookEnv();
  if (!argv || signal.aborted) return undefined;
  argv.push("claude-bridge", "question", state.id);
  const input = JSON.stringify(withProof(state, { address, input: { questions } }));
  const stream = $.process.spawn({ argv, input, env });
  const end = () => { void stream.return(undefined).catch(() => {}); };
  signal.addEventListener("abort", end, { once: true });
  let stdout = "";
  try {
    for await (const chunk of stream) {
      if (chunk.stream !== "stdout") continue;
      stdout += chunk.text;
      if (stdout.length > 64 * 1024) return undefined;
    }
  } finally {
    signal.removeEventListener("abort", end);
  }
  return stdout && !signal.aborted ? JSON.parse(stdout).data : undefined;
}

// Holds a request open until ReviewQ names a stop of `turnId`, or until `signal` aborts, which
// ends the helper. Answers the named stop, or nothing when the request ended without one.
export async function waitForStop($, state, turnId, signal) {
  const argv = await programArgv($);
  const env = argv && await $.process.hookEnv();
  if (!argv || signal.aborted) return undefined;
  argv.push("claude-bridge", "interrupt", state.id);
  const input = JSON.stringify(withProof(state, { generation: state.generation, turnId }));
  const stream = $.process.spawn({ argv, input, env });
  const end = () => { void stream.return(undefined).catch(() => {}); };
  signal.addEventListener("abort", end, { once: true });
  let stdout = "";
  try {
    for await (const chunk of stream) {
      if (chunk.stream !== "stdout") continue;
      stdout += chunk.text;
      if (stdout.length > 4096) return undefined;
    }
  } finally {
    signal.removeEventListener("abort", end);
  }
  return stdout && !signal.aborted ? JSON.parse(stdout).data : undefined;
}

async function programArgv($) {
  const home = await $.env.get("HOME");
  const binary = await $.env.get("REVIEWQ_BIN");
  if (!home?.startsWith("/") || (binary && !binary.startsWith("/"))) {
    return undefined;
  }
  return [binary || `${home}/.local/bin/reviewq`, "internal"];
}

// `state` names the session and carries the companion's proof: a secret made with its
// generation that Claude Code holds with the session's plugin state. It reaches the helper on standard input,
// never in argv or the environment, which other processes of the same user can read.
function withProof(state, value) {
  return state.proof ? { ...value, proof: state.proof } : value;
}
