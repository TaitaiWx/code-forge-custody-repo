import { Passkeys } from './api'

export function supportsPasskeys(): boolean {
  return window.isSecureContext && typeof PublicKeyCredential !== 'undefined'
    && typeof PublicKeyCredential.parseCreationOptionsFromJSON === 'function'
    && typeof PublicKeyCredential.parseRequestOptionsFromJSON === 'function'
    && typeof PublicKeyCredential.prototype.toJSON === 'function'
}

export async function registerPasskey(input: Parameters<typeof Passkeys.beginRegistration>[0]) {
  const { challenge_id, public_key } = await Passkeys.beginRegistration(input)
  const credential = await navigator.credentials.create({
    publicKey: PublicKeyCredential.parseCreationOptionsFromJSON(public_key),
  })
  if (!(credential instanceof PublicKeyCredential)) return null
  return Passkeys.finishRegistration(challenge_id, credential.toJSON())
}

export async function loginWithPasskey() {
  const { challenge_id, public_key } = await Passkeys.beginLogin()
  const credential = await navigator.credentials.get({
    publicKey: PublicKeyCredential.parseRequestOptionsFromJSON(public_key),
  })
  if (!(credential instanceof PublicKeyCredential)) return null
  return Passkeys.finishLogin(challenge_id, credential.toJSON())
}
