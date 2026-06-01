// Generates the JS golden oracle for the Rust clearance-engine parity tests.
//
// It extracts the EXACT inlined `COILS` / `PARAMS` data and the verbatim coil-math
// + `clearances()` functions out of the original viewer HTML, evaluates them in
// Node, and writes three fixtures consumed by `crates/core/tests`:
//   - coils.json              the 10 coil centerlines (the analysis input)
//   - params.json             the physical parameters
//   - clearances_golden.json  clearances(COILS, PARAMS) — the oracle output
//   - frames_coil10.json      frames(COILS["10"], PARAMS.winding_R0) — geom oracle
//
// Re-run after any change to the HTML's clearance math:
//   node tools/gen_golden.mjs ../hbt_coil_clearance_viewer.html crates/core/tests/golden
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const [htmlPath, outDir] = process.argv.slice(2);
if (!htmlPath || !outDir) {
  console.error("usage: node gen_golden.mjs <viewer.html> <out-dir>");
  process.exit(2);
}

const html = readFileSync(htmlPath, "utf8");

// `COILS` and `PARAMS` are each a single-line `let NAME = {…};` literal.
const grabObject = (name) => {
  const m = html.match(new RegExp(`let\\s+${name}\\s*=\\s*(\\{[\\s\\S]*?\\});`));
  if (!m) throw new Error(`could not find ${name} literal in HTML`);
  return m[1];
};

// The coil math + clearances live verbatim between these two banner comments.
const fnStart = html.indexOf("/* ---- coil math");
const fnEnd = html.indexOf("/* ---- scene ---- */");
if (fnStart < 0 || fnEnd < 0 || fnEnd < fnStart) {
  throw new Error("could not locate the coil-math function block in HTML");
}
const fnBlock = html.slice(fnStart, fnEnd);

const coilsLiteral = grabObject("COILS");
const paramsLiteral = grabObject("PARAMS");

// Evaluate the verbatim functions, then run the oracle on the verbatim data.
const driver = `
${fnBlock}
const COILS = ${coilsLiteral};
const PARAMS = ${paramsLiteral};
return {
  coils: COILS,
  params: PARAMS,
  report: clearances(COILS, PARAMS),
  framesCoil10: frames(COILS["10"], PARAMS.winding_R0),
};
`;
const { coils, params, report, framesCoil10 } = new Function(driver)();

const write = (file, obj) =>
  writeFileSync(join(outDir, file), JSON.stringify(obj, null, 2) + "\n");

write("coils.json", coils);
write("params.json", params);
write("clearances_golden.json", report);
write("frames_coil10.json", framesCoil10);

const nCoils = Object.keys(coils).length;
console.log(
  `wrote golden: ${nCoils} coils | ccMin=${report.ccMin.toFixed(3)}mm ` +
    `wallMin=${report.wallMin.toFixed(3)}mm shellMin=${report.shellMin.toFixed(3)}mm ` +
    `pair=${report.ccPair.join("-")}`,
);
