#if RD_NATIVE_DESKTOP
using System.Security.Cryptography;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal static class NativeMobileIdentity
{
    internal static Dictionary<string, string> Headers(string root, string method, string path, byte[] body, string? sessionKey)
    {
        byte[] response = NativeSecurity.Invoke("rd_mobile_identity", 1,
            new { root = Path.GetFullPath(root), method, path, body, sessionKey });
        return JsonSerializer.Deserialize<Dictionary<string, string>>(response, Json.Options)
            ?? throw new CryptographicException("Missing device proof.");
    }

    internal static MobileEnrollmentEnvelope Enroll(string root, MobileEnrollmentRequest phone, InternetSettings relay,
        DateTimeOffset now, MobileComputer[]? computers, bool receiveOnly, string trustedPublicKey)
    {
        MobileEnrollmentEnvelope Create(MobileComputer[]? saved) => MobileController.Query<MobileEnrollmentEnvelope>(new
        {
            op = "enroll", root = Path.GetFullPath(root), authority = trustedPublicKey,
            signing = phone.PublicKey, encryption = phone.EncryptionKey, relay.RelayUrl, relay.GroupId,
            now = now.ToUnixTimeSeconds(), receiveOnly, computers = saved
        });
        var result = Create(computers);
        // System.Text.Json can escape base64 characters. Check the actual wire
        // size too, keeping the roster optional for large fleets.
        return computers != null && JsonSerializer.SerializeToUtf8Bytes(result, Json.Options).Length > MobileEnrollment.MaximumBytes
            ? Create(null) : result;
    }

    internal static T Response<T>(object command)
    {
        try { return MobileController.Query<T>(command); }
        catch (CryptographicException ex) { throw new InvalidDataException("Invalid phone pairing response.", ex); }
    }
}
#endif
