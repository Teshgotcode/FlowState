/**
 * Keeps the English and Norwegian UI complete, so switching the app language
 * switches everything. Fails on:
 *
 *   (a) a key that exists in `en` or `no` but not in the other;
 *   (b) a `no` value identical to its `en` value (an English leftover),
 *       unless the key is allow-listed (brand names, units, key names);
 *   (c) user-facing string literals hard-coded in .tsx JSX: text children,
 *       text attributes (title, placeholder, alt, aria-label, label),
 *       label/title/description object fields and toast("...") calls;
 *   (d) Norwegian letters (æ, ø, å) in src/ code outside the locale files,
 *       tests and preview fixtures: Norwegian copy belongs in `no`.
 *   (e) a catalog model description (upstream English) without its
 *       `modelDescriptions` key, so a catalog sync cannot leak English.
 *
 * Exceptions live in `scripts/ui-language-allowlist.json`, each with a
 * reason. A single line can be waived with an `i18n-allow: <reason>` comment
 * on that line or the line above it.
 */
import fs from "fs";
import path from "path";
import ts from "typescript";
import { fileURLToPath } from "url";

const ROOT = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");
const SRC = path.join(ROOT, "src");
const LOCALES = path.join(SRC, "i18n", "locales");

interface Allowlist {
  sameValue: Record<string, string>;
  literals: Record<string, string>;
  norwegianText: Record<string, string>;
}

const allow: Allowlist = JSON.parse(
  fs.readFileSync(
    path.join(ROOT, "scripts", "ui-language-allowlist.json"),
    "utf8",
  ),
);

type Json = Record<string, unknown>;

const flatten = (obj: Json, prefix = "", out: Record<string, string> = {}) => {
  for (const [key, value] of Object.entries(obj)) {
    const full = prefix ? `${prefix}.${key}` : key;
    if (value && typeof value === "object" && !Array.isArray(value)) {
      flatten(value as Json, full, out);
    } else {
      out[full] = String(value);
    }
  }
  return out;
};

const readLocale = (code: string) =>
  flatten(
    JSON.parse(
      fs.readFileSync(path.join(LOCALES, code, "translation.json"), "utf8"),
    ),
  );

const problems: string[] = [];
const rel = (file: string) => path.relative(ROOT, file);

// (a) + (b): key parity and English leftovers.
const en = readLocale("en");
const no = readLocale("no");
for (const key of Object.keys(en)) {
  if (!(key in no)) problems.push(`[missing no] ${key}`);
}
for (const key of Object.keys(no)) {
  if (!(key in en)) problems.push(`[missing en] ${key}`);
}
for (const [key, value] of Object.entries(en)) {
  if (no[key] === value && /\p{L}/u.test(value) && !(key in allow.sameValue)) {
    problems.push(`[untranslated no] ${key} = ${JSON.stringify(value)}`);
  }
}
for (const key of Object.keys(allow.sameValue)) {
  if (!(key in en)) problems.push(`[stale allowlist sameValue] ${key}`);
}

// Catalog model descriptions come from upstream in English; each one needs a
// `modelDescriptions` key (dots become underscores) whose English value
// matches the catalog, so a re-synced catalog cannot slip English into `no`.
const catalog = JSON.parse(
  fs.readFileSync(
    path.join(ROOT, "src-tauri", "src", "catalog", "catalog.json"),
    "utf8",
  ),
);
const catalogModels: { id: string; description: string }[] = [];
const collectModels = (node: unknown) => {
  if (Array.isArray(node)) return node.forEach(collectModels);
  if (node && typeof node === "object") {
    const obj = node as Record<string, unknown>;
    if (
      typeof obj.id === "string" &&
      typeof obj.description === "string" &&
      "role" in obj
    ) {
      catalogModels.push(obj as { id: string; description: string });
    }
    Object.values(obj).forEach(collectModels);
  }
};
collectModels(catalog);
for (const model of catalogModels) {
  if (!model.description) continue;
  const key = `modelDescriptions.${model.id.replace(/\./g, "_")}`;
  if (en[key] !== model.description) {
    problems.push(
      `[catalog description] ${key} must be ${JSON.stringify(model.description)} in en (and translated in no)`,
    );
  }
}

// Source walk shared by (c) and (d).
const SKIP_DIRS = [path.join(SRC, "preview"), LOCALES];
/** Dev-only preview entry points that render fixtures, never shipped UI. */
const PREVIEW_FILES = [path.join(SRC, "overlay", "preview.tsx")];
const isSkipped = (file: string) =>
  SKIP_DIRS.some((dir) => file.startsWith(dir + path.sep)) ||
  PREVIEW_FILES.includes(file) ||
  /\.test\.tsx?$/.test(file) ||
  /\.(no|nb)\.md$/.test(file) ||
  file.endsWith(path.join("src", "bindings.ts"));

const walk = (dir: string): string[] =>
  fs.readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) return walk(full);
    return [full];
  });

const files = walk(SRC).filter((f) => !isSkipped(f));

/** Attributes and object fields whose string value a user reads or hears. */
const TEXT_NAMES = new Set([
  "title",
  "placeholder",
  "alt",
  "label",
  "aria-label",
  "aria-description",
  "aria-placeholder",
  "aria-roledescription",
  "aria-valuetext",
  "description",
  "tooltip",
  "heading",
  "subtitle",
  "emptyText",
]);
const LETTERS = /\p{L}{2,}/u;
/** Class lists and ids (`font-medium`, `recording_overlay`), not prose. */
const IDENTIFIER_LIKE = /^[a-z0-9\-_:./[\]%()]+( [a-z0-9\-_:./[\]%()]+)*$/;
const NORWEGIAN = /[æøåÆØÅ]/;

const waived = (sf: ts.SourceFile, node: ts.Node) => {
  const line = sf.getLineAndCharacterOfPosition(node.getStart(sf)).line;
  const lines = sf.text.split("\n");
  return [line, line - 1].some(
    (l) => l >= 0 && /i18n-allow/.test(lines[l] ?? ""),
  );
};

const literalText = (node: ts.Node): string | null => {
  if (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node))
    return node.text;
  if (ts.isTemplateExpression(node)) {
    return [
      node.head.text,
      ...node.templateSpans.map((s) => s.literal.text),
    ].join(" ");
  }
  return null;
};

const propName = (
  name: ts.PropertyName | ts.BindingName | ts.JsxAttributeName,
): string | null => {
  if (ts.isIdentifier(name) || ts.isStringLiteral(name)) return name.text;
  if (ts.isJsxNamespacedName?.(name as ts.Node)) return null;
  return null;
};

const isToastCall = (node: ts.CallExpression) => {
  const callee = node.expression;
  if (ts.isIdentifier(callee)) return callee.text === "toast";
  return (
    ts.isPropertyAccessExpression(callee) &&
    ts.isIdentifier(callee.expression) &&
    callee.expression.text === "toast"
  );
};

const flagLiteral = (
  sf: ts.SourceFile,
  node: ts.Node,
  text: string,
  why: string,
) => {
  const trimmed = text.replace(/\s+/g, " ").trim();
  if (!LETTERS.test(trimmed)) return;
  if (trimmed in allow.literals) return;
  if (waived(sf, node)) return;
  const { line } = sf.getLineAndCharacterOfPosition(node.getStart(sf));
  problems.push(
    `[hard-coded ${why}] ${rel(sf.fileName)}:${line + 1} ${JSON.stringify(trimmed)}`,
  );
};

const checkSource = (file: string) => {
  const text = fs.readFileSync(file, "utf8");
  const isTsx = file.endsWith(".tsx");
  const sf = ts.createSourceFile(
    file,
    text,
    ts.ScriptTarget.Latest,
    true,
    isTsx ? ts.ScriptKind.TSX : ts.ScriptKind.TS,
  );

  const visit = (node: ts.Node) => {
    // (d) Norwegian letters in any string or JSX text; comments are skipped.
    const value = ts.isJsxText(node) ? node.text : literalText(node);
    if (value !== null && NORWEGIAN.test(value) && !waived(sf, node)) {
      const key = `${rel(file)}: ${value.trim()}`;
      if (!(key in allow.norwegianText)) {
        const { line } = sf.getLineAndCharacterOfPosition(node.getStart(sf));
        problems.push(
          `[norwegian in code] ${rel(file)}:${line + 1} ${JSON.stringify(value.trim())}`,
        );
      }
    }

    if (isTsx) {
      // (c) JSX text children and {"literal"} children.
      const inStyleTag =
        !!node.parent &&
        ts.isJsxElement(node.parent) &&
        node.parent.openingElement.tagName.getText(sf) === "style";
      if (ts.isJsxText(node) && !inStyleTag)
        flagLiteral(sf, node, node.text, "jsx text");
      if (
        ts.isJsxExpression(node) &&
        node.expression &&
        (ts.isJsxElement(node.parent) || ts.isJsxFragment(node.parent)) &&
        !inStyleTag
      ) {
        const t = literalText(node.expression);
        if (t !== null) flagLiteral(sf, node, t, "jsx text");
      }
      // Text attributes.
      if (ts.isJsxAttribute(node) && node.initializer) {
        const name = ts.isIdentifier(node.name) ? node.name.text : null;
        if (name && TEXT_NAMES.has(name)) {
          const init = node.initializer;
          const t = ts.isStringLiteral(init)
            ? init.text
            : ts.isJsxExpression(init) && init.expression
              ? literalText(init.expression)
              : null;
          if (t !== null) flagLiteral(sf, node, t, `attribute ${name}`);
        }
      }
      // { label: "…" } option tables and placeholder = "…" defaults.
      if (
        (ts.isPropertyAssignment(node) || ts.isBindingElement(node)) &&
        node.initializer
      ) {
        const name = ts.isPropertyAssignment(node)
          ? propName(node.name)
          : node.propertyName
            ? propName(node.propertyName)
            : propName(node.name);
        const t = literalText(node.initializer);
        if (
          name &&
          TEXT_NAMES.has(name) &&
          t !== null &&
          !IDENTIFIER_LIKE.test(t.trim())
        ) {
          flagLiteral(sf, node, t, `field ${name}`);
        }
      }
    }

    // toast("…") in .ts and .tsx alike.
    if (ts.isCallExpression(node) && isToastCall(node) && node.arguments[0]) {
      const t = literalText(node.arguments[0]);
      if (t !== null) flagLiteral(sf, node, t, "toast");
    }

    ts.forEachChild(node, visit);
  };
  visit(sf);
};

for (const file of files) {
  if (/\.tsx?$/.test(file)) {
    checkSource(file);
  } else if (/\.(html|css|md|json)$/.test(file)) {
    const text = fs.readFileSync(file, "utf8");
    text.split("\n").forEach((line, i) => {
      if (!NORWEGIAN.test(line)) return;
      const key = `${rel(file)}: ${line.trim()}`;
      if (key in allow.norwegianText) return;
      problems.push(
        `[norwegian in code] ${rel(file)}:${i + 1} ${JSON.stringify(line.trim())}`,
      );
    });
  }
}

if (problems.length > 0) {
  console.error(problems.join("\n"));
  console.error(
    `\n${problems.length} UI-language problem(s). Translate them, or add a reasoned entry to scripts/ui-language-allowlist.json.`,
  );
  process.exit(1);
}
console.log(
  `UI language OK: ${Object.keys(en).length} keys in en and no, ${files.length} source files clean.`,
);
