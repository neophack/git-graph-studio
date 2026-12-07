// The node half of js_bench: run every <name>.bench.js listed in benches.txt,
// print `name\tcheck\tt1,t2,...` per bench (tab-separated; check is JSON.stringify'd).
const fs = require('fs');
const path = require('path');
const dir = process.argv[2];
const itersDefault = parseInt(process.argv[3] || '3', 10);
const list = fs.readFileSync(path.join(dir, 'benches.txt'), 'utf8').trim().split('\n');

const maybe = (v) => (v && typeof v.then === 'function') ? v : Promise.resolve(v);
// benches call require('crypto') etc. — indirect eval sees only globals
globalThis.require = require;

(async () => {
	for (const line of list) {
		const [name, itersStr] = line.trim().split(/\s+/);
		const iters = parseInt(itersStr || String(itersDefault), 10);
		const src = fs.readFileSync(path.join(dir, name + '.bench.js'), 'utf8');
		try {
			(0, eval)(src);
			const checkValue = await maybe(globalThis.__check());
			const check = JSON.stringify(checkValue);
			if (globalThis.__bench) {
				await maybe(globalThis.__bench()); // warmup
				const times = [];
				for (let i = 0; i < iters; i++) {
					const t0 = process.hrtime.bigint();
					await maybe(globalThis.__bench());
					times.push(Number(process.hrtime.bigint() - t0) / 1e6);
				}
				console.log(name + '\t' + check + '\t' + times.map(t => t.toFixed(2)).join(','));
			} else {
				console.log(name + '\t' + check + '\t');
			}
		} catch (e) {
			console.log(name + '\tERR: ' + (e && e.message) + '\t');
		}
	}
})().catch((e) => { console.error(e); process.exit(1); });
