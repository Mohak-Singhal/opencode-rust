'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const {verify} = require('../bin/install-windows.js');

function signedFixture(archive = Buffer.from('signed archive')) {
  const pair = crypto.generateKeyPairSync('ed25519');
  const publicKey = pair.publicKey.export({format: 'der', type: 'spki'}).subarray(-32);
  const name = 'opencode-rs-v2.6.3-rs.4-windows-x64.zip';
  const sums = Buffer.from(`${crypto.createHash('sha256').update(archive).digest('hex')}  ${name}\n`);
  const keyId = crypto.createHash('sha256').update(publicKey).digest().subarray(0, 8);
  const signature = Buffer.concat([keyId, crypto.sign(null, sums, pair.privateKey)]).toString('base64');
  return {archive, name, sums, signature, publicKeyHex: publicKey.toString('hex')};
}

test('Windows installer verifies signed archive checksums', () => {
  const fixture = signedFixture();
  assert.doesNotThrow(() => verify(fixture.sums, fixture.signature, fixture.archive, fixture.name, fixture.publicKeyHex));
});

test('Windows installer rejects modified archives and incorrect checksums', () => {
  const fixture = signedFixture();
  assert.throws(() => verify(fixture.sums, fixture.signature, Buffer.from('modified'), fixture.name, fixture.publicKeyHex), /checksum mismatch/);
  const badSums = Buffer.from(fixture.sums.toString().replace(/^[a-f0-9]/, '0'));
  assert.throws(() => verify(badSums, fixture.signature, fixture.archive, fixture.name, fixture.publicKeyHex), /signature verification failed/);
});

test('Windows installer rejects invalid and wrong-key signatures', () => {
  const fixture = signedFixture();
  assert.throws(() => verify(fixture.sums, 'not a signature', fixture.archive, fixture.name, fixture.publicKeyHex), /signature header/);
  const other = crypto.generateKeyPairSync('ed25519').publicKey.export({format: 'der', type: 'spki'}).subarray(-32).toString('hex');
  assert.throws(() => verify(fixture.sums, fixture.signature, fixture.archive, fixture.name, other), /signature header/);
});

test('Windows installer rejects missing and duplicate checksum entries', () => {
  const fixture = signedFixture();
  const missing = Buffer.from('');
  const pair = crypto.generateKeyPairSync('ed25519');
  const publicKey = pair.publicKey.export({format: 'der', type: 'spki'}).subarray(-32);
  const duplicateSums = Buffer.from(`${fixture.sums}${fixture.sums}`);
  const duplicateSig = Buffer.concat([crypto.createHash('sha256').update(publicKey).digest().subarray(0, 8), crypto.sign(null, duplicateSums, pair.privateKey)]).toString('base64');
  assert.throws(() => verify(missing, fixture.signature, fixture.archive, fixture.name, fixture.publicKeyHex), /signature verification failed/);
  assert.throws(() => verify(duplicateSums, duplicateSig, fixture.archive, fixture.name, publicKey.toString('hex')), /duplicate release checksum/);
});
