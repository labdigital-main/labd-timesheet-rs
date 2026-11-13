// Copy the version that `changeset version` wrote to package.json into
// Cargo.toml and Cargo.lock, so the Version Packages PR carries all three.
import { readFileSync, writeFileSync } from "node:fs";

const { name, version } = JSON.parse(readFileSync("package.json", "utf8"));

function replaceOnce(file, re, value) {
  const text = readFileSync(file, "utf8");
  if (!re.test(text)) throw new Error(`${file}: version of ${name} not found`);
  writeFileSync(file, text.replace(re, `$1${value}$2`));
}

// [package] version (the first `version = ` before any other table)
replaceOnce("Cargo.toml", /(\[package\][^[]*?\nversion = ")[^"]*(")/, version);
// the lockfile entry of this crate
replaceOnce("Cargo.lock", new RegExp(`(\\[\\[package\\]\\]\\nname = "${name}"\\nversion = ")[^"]*(")`), version);
console.log(`synced ${name} ${version} to Cargo.toml and Cargo.lock`);
