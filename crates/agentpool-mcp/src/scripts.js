// What a script finds besides JavaScript itself. The functions with `__` are the server's; each gets
// the place it was called from first, as the error of a promise does not tell it.

const at = () => new Error().stack;
const text = (value) => {
  if (typeof value === "string") return value;
  if (value instanceof Error) return String(value);
  try {
    return JSON.stringify(value) ?? String(value);
  } catch {
    return String(value);
  }
};
const log = (...values) => __log(values.map(text).join(" "));

const ask = async (request) => {
  const from = at();
  return await __ask(from, request);
};
const agents = async (request) => {
  const from = at();
  return await __agents(from, request ?? {});
};
const sessions = async (request) => {
  const from = at();
  return await __sessions(from, request ?? {});
};
const result = async (id) => {
  const from = at();
  return await __result(from, id);
};
const sleep = async (ms) => {
  const from = at();
  await __sleep(from, ms);
};

return {
  ask, agents, sessions, result, sleep,
  console: { log, info: log, debug: log, warn: log, error: log, dir: log, table: log },
};
