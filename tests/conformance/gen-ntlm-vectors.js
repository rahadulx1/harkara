// Writes tests/golden/ntlm-vectors.json from httpntlm with a fixed clock and random source.
const fs = require('fs'), path = require('path');
const NOW = Date.UTC(2024, 0, 2, 3, 4, 5);
Date.now = () => NOW;
Math.random = () => 0.5;
const { ntlm } = require('httpntlm');
const UNICODE = 1, NTLM = 0x200, EXTENDED = 0x80000, INFO = 0x800000;
function challenge(flags) {
  const info = Buffer.from('0200040044004f0001000400530056000000 0000'.replace(/ /g, ''), 'hex');
  const b = Buffer.alloc(48 + (flags & INFO ? info.length : 0));
  b.write('NTLMSSP\0'); b.writeUInt32LE(2, 8); b.writeUInt32LE(48, 16); b.writeUInt32LE(flags, 20);
  Buffer.from('0123456789abcdef', 'hex').copy(b, 24);
  if (flags & INFO) { b.writeUInt16LE(info.length, 40); b.writeUInt16LE(info.length, 42); b.writeUInt32LE(48, 44); info.copy(b, 48); }
  return 'NTLM ' + b.toString('base64');
}
const user = { domain: 'Dom', workstation: 'ws', username: 'User', password: 'Pässword' };
const out = { now: NOW / 1000, clientChallenge: '80'.repeat(8), user, type1: [], type3: [] };
for (const [domain, workstation] of [['Dom', 'ws'], ['', '']]) out.type1.push({ domain, workstation, message: ntlm.createType1Message({ domain, workstation }) });
for (const flags of [UNICODE | NTLM | EXTENDED | INFO, UNICODE | NTLM | EXTENDED, UNICODE | NTLM, NTLM]) {
  const c = challenge(flags);
  out.type3.push({ challenge: c, message: ntlm.createType3Message(ntlm.parseType2Message(c, () => {}), { ...user }) });
}
fs.writeFileSync(path.resolve(__dirname, '../golden/ntlm-vectors.json'), JSON.stringify(out, null, 1) + '\n');
