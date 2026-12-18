const PASSWORD_CHARSET = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789-_.!@#$%^&*";

export const GENERATED_PASSWORD_LENGTH = 24;

/** Random password from the platform CSPRNG; rejection sampling keeps every character equally likely. */
export function generatePassword(length: number = GENERATED_PASSWORD_LENGTH): string {
	const limit = 256 - (256 % PASSWORD_CHARSET.length);
	let result = "";
	while (result.length < length) {
		const bytes = crypto.getRandomValues(new Uint8Array(length));
		for (const byte of bytes) {
			if (byte < limit && result.length < length) {
				result += PASSWORD_CHARSET[byte % PASSWORD_CHARSET.length];
			}
		}
	}
	return result;
}
