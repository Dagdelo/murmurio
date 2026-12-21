// SPDX-License-Identifier: AGPL-3.0-or-later
// Node 24+ with TypeScript support and tar. Run with the published archive path. Add --write to regenerate.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {createReadStream, mkdtempSync, readFileSync, rmSync, writeFileSync} from 'node:fs';
import {stripTypeScriptTypes} from 'node:module';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

const sha256 = 'a61fa5a1cb69e43ffb7369e6b0d6d5e92b2317102875f7e6de7c2a2bd70bd488';
const prefix = 'tetatet-source-v1.5.4/fluxer_desktop/src/engine/tetatet/';
const modules = ['SttTypes', 'VadGate', 'LocalAgreement', 'HallucinationGuard', 'DecodeScheduler', 'SttHostProcess'];
const inputs = new URL('../reference/host/inputs.json', import.meta.url);
const output = new URL('v1.json', inputs);
const [archive, flag] = process.argv.slice(2);
assert(archive && (!flag || flag === '--write'), 'usage: node scripts/reference-host.mjs v1.tar.gz [--write]');

const archiveHash = createHash('sha256');
for await (const chunk of createReadStream(archive)) archiveHash.update(chunk);
assert.equal(archiveHash.digest('hex'), sha256, 'unexpected v1.5.4 archive');

// Only these two functions and their constants are needed from the Electron host.
function hostRules(source) {
    const take = pattern => {
        const match = source.match(pattern);
        assert(match, 'upstream host rule missing');
        return match[0];
    };
    return [
        take(/^const INTERIM_LOAD_FACTOR = .*;$/m),
        take(/^const PROMPT_MAX_CHARS = .*;$/m),
        'export ' + take(/^function promptTail\(.*?^\}/ms),
        'export class Cadence {',
        take(/^\s*private interimGapMs\(.*?^\t\}/ms),
        '}',
    ].join('\n');
}

async function loadReference() {
    const dir = mkdtempSync(join(tmpdir(), 'murmurio-host-'));
    try {
        execFileSync('tar', ['-xzf', resolve(archive), '-C', dir, '--strip-components=5',
            ...modules.map(name => prefix + name + '.ts')]);
        for (const name of modules) {
            const text = readFileSync(join(dir, name + '.ts'), 'utf8');
            const ts = name === 'SttHostProcess' ? hostRules(text) : text;
            const js = stripTypeScriptTypes(ts).replaceAll(/'@electron\/engine\/tetatet\/(\w+)'/g, (_, dep) => "'./" + dep + ".mjs'");
            writeFileSync(join(dir, name + '.mjs'), js);
        }
        const loaded = await Promise.all(modules.map(name => import(pathToFileURL(join(dir, name + '.mjs')))));
        return Object.assign({}, ...loaded);
    } finally {
        rmSync(dir, {recursive: true, force: true});
    }
}

const ref = await loadReference();
const gate = new ref.VadGate({silenceMs: 300});
const agreement = new ref.LocalAgreement();
const scheduler = new ref.DecodeScheduler();
const cadence = new ref.Cadence();
const input = JSON.parse(readFileSync(inputs, 'utf8'));

function boundary(step) {
    const spans = step.spans.map(([startSample, endSample]) => ({startSample, endSample}));
    const emitted = gate.advance(spans, step.processed);
    if (step.eof) emitted.push(...gate.flush());
    const events = emitted.map(event => {
        switch (event.type) {
            case 'start': return ['begin', event.startSample];
            case 'end': return ['end', event.startSample, event.endSample];
            case 'discard': return ['discard'];
            default: assert.fail('unexpected boundary');
        }
    });
    return {...step, events, last_speech: gate.lastSpeechSample};
}

function preview(step) {
    if (step.slide_ms !== null) agreement.commitThrough(step.slide_ms);
    const words = step.words.map(([t, startMs, endMs]) => ({t, startMs, endMs, p: 0.8}));
    const {stable, tentative} = agreement.push(words);
    return {...step, text: ref.joinWords([...stable, ...tentative]), stable: stable.length,
        prompt: ref.promptTail(agreement.committedText()), window_ms: agreement.windowStartMs(0)};
}

function schedule(step) {
    let job;
    let queued = [];
    let id = step.id;
    switch (step.op) {
        case 'enqueue':
            id = scheduler.allocateReqId();
            job = scheduler.enqueue({reqId: id, kind: step.kind, grantId: step.source,
                source: step.source === 'mic' ? 'assisted.mic' : 'assisted.system',
                utteranceId: step.source, payload: null});
            break;
        case 'next':
            job = scheduler.next();
            break;
        case 'complete':
            job = scheduler.complete(id);
            break;
        case 'cancel': {
            const removed = scheduler.cancelGrant(step.source);
            queued = removed.queued.map(value => value.reqId);
            job = removed.inFlight;
            break;
        }
        default: assert.fail('unexpected scheduler operation');
    }
    return {...step, id, result: job?.reqId ?? null, queued,
        running: scheduler.inFlight?.reqId ?? null, depth: scheduler.depth};
}

function timing(step) {
    cadence.interimMs = 350;
    cadence.interimCostMs = step.cost_ms;
    cadence.sources = Array.from({length: step.speaking}, () => ({utterance: {}}));
    return {...step, gap_ms: cadence.interimGapMs({startSample: 0, lastInterimSample: step.first ? 0 : 5600})};
}

const cases = {
    gate: input.gate.map(boundary),
    agreement: input.agreement.map(preview),
    guard: input.guard.map(step => ({...step, verdict: ref.guardResult({
        text: step.text, noSpeechProb: step.no_speech, vadFoundSpeech: step.vad,
    })})),
    scheduler: input.scheduler.map(schedule),
    timing: input.timing.map(timing),
};

// Windows checkouts may use CRLF. Hash local text in its canonical LF form.
const readText = file => readFileSync(file, 'utf8').replaceAll('\r\n', '\n');
const hash = file => createHash('sha256').update(readText(file)).digest('hex');
const provenance = {release: 'v1.5.4', commit: '6927e45b2390cb86af6cc627137ae1019989763f',
    archive_sha256: sha256, runner_sha256: hash(new URL(import.meta.url)),
    inputs_sha256: hash(inputs)};
const lines = ['  "version": 1', '  "provenance": ' + JSON.stringify(provenance)];
for (const [name, steps] of Object.entries(cases)) {
    lines.push('  "' + name + '": [\n    ' + steps.map(step => JSON.stringify(step)).join(',\n    ') + '\n  ]');
}
const encoded = '{\n' + lines.join(',\n') + '\n}\n';
assert(Object.values(cases).every(steps => steps.length > 0));
if (flag === '--write') writeFileSync(output, encoded);
else assert.equal(encoded, readText(output), 'v1 host vectors changed');
console.log('Verified v1.5.4 host vectors:', hash(output));
