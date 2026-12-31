using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text.Json;
using RemoteDebugger.Core;

namespace RemoteDebugger;

internal sealed class UpdateAdminStore(string root, string trustedPublicKey = UpdateAdminProof.TrustedPublicKey)
{
#if RD_NATIVE_DESKTOP
    private sealed record Recovery(byte[] ProtectedKey, InternetSettings? Settings);
#else
    private sealed record Recovery(string Kind, string PrivateKey, InternetSettings? Settings);
    private const string RecoveryKind = "RemoteDebugger.AdminRecovery.v1";
#endif
    private string KeyPath => Path.Combine(root, "update-admin.dpapi");
    internal string PendingPath => Path.Combine(root, "admin.pending.rdadmin");

    // Only the two idle observers use this gate. Authorization always opens the real key.
    private (DateTime Key, DateTime Profile, DateTime Consent, DateTime Directory) observed;
    private long nextFullCheck;
    internal bool RoleRefreshDue(long now, bool active)
    {
        if (active) { nextFullCheck = 0; return true; }
        try
        {
            // Directory changes include creation/removal of the private-access revocation marker.
            var current = (File.GetLastWriteTimeUtc(KeyPath), File.GetLastWriteTimeUtc(Path.Combine(root, "internet.dpapi")),
                File.GetLastWriteTimeUtc(Path.Combine(root, "support-enabled.json")), Directory.GetLastWriteTimeUtc(root));
            if (now < nextFullCheck && observed == current) return false;
            observed = current;
            nextFullCheck = now + 30_000;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { nextFullCheck = 0; }
        return true;
    }

    public bool IsAdmin
    {
        get
        {
            if (!File.Exists(KeyPath)) return false;
#if RD_NATIVE_DESKTOP
            try { return UpdateAdminProof.Query(1, new { root = Path.GetFullPath(root), trusted = trustedPublicKey })[0] == 1; }
#else
            try { using var key = Open(); return true; }
#endif
            catch (Exception ex) when (ex is IOException or CryptographicException or UnauthorizedAccessException) { return false; }
        }
    }

#if !RD_NATIVE_DESKTOP
    private ECDsa Open()
    {
        byte[] bytes = Vault.Read(KeyPath);
        try { return ReadKey(bytes); }
        finally { CryptographicOperations.ZeroMemory(bytes); }
    }

    private ECDsa ReadKey(byte[] bytes)
    {
        var key = ECDsa.Create();
        try
        {
            key.ImportPkcs8PrivateKey(bytes, out int consumed);
            if (consumed != bytes.Length || Convert.ToBase64String(key.ExportSubjectPublicKeyInfo()) != trustedPublicKey)
                throw new CryptographicException("This recovery key is not the enrolled update administrator.");
            return key;
        }
        catch { key.Dispose(); throw; }
    }

    internal CatalogEntry Sign(CatalogEntry entry)
    {
        RequireController();
        using var key = Open();
        return entry.Sign(key);
    }

    internal MaintenanceOrder Sign(MaintenanceOrder order)
    {
        RequireController();
        using var key = Open();
        return order.Sign(key);
    }
#endif

    public string Sign(string nonce, string target, string operation, string binary)
    {
#if RD_NATIVE_DESKTOP
        return Convert.ToBase64String(UpdateAdminProof.Query(2, new
        {
            root = Path.GetFullPath(root), trusted = trustedPublicKey, nonce, target, operation, binary
        }));
#else
        using var key = Open();
        return UpdateAdminProof.Sign(key, nonce, target, operation, binary);
#endif
    }

    // Keep recovery authority intact, but a removed PC cannot use this private profile.
    internal bool CanControl
    {
        get
        {
            if (!IsAdmin) return false;
            try { return InternetSettings.Load(root) is not { } settings || !PrivateAccess.IsRemoved(root, settings); }
            catch (Exception ex) when (ex is IOException or CryptographicException or JsonException or UnauthorizedAccessException or ArgumentException)
            { return false; }
        }
    }

    public void RequireController()
    {
        if (!CanControl) throw new UnauthorizedAccessException("Only an enrolled controller can discover or support another device.");
    }

    public X509Certificate2 CreateClientCertificate()
    {
        RequireController();
#if RD_NATIVE_DESKTOP
        return NativeIdentity.Controller(root, trustedPublicKey);
#else
        using var key = Open();
        var request = new CertificateRequest("CN=RemoteDebugger Controller", key, HashAlgorithmName.SHA256);
        request.CertificateExtensions.Add(new X509KeyUsageExtension(X509KeyUsageFlags.DigitalSignature, true));
        request.CertificateExtensions.Add(new X509EnhancedKeyUsageExtension(
            new OidCollection { new("1.3.6.1.5.5.7.3.2") }, true));
        using var generated = request.CreateSelfSigned(DateTimeOffset.UtcNow.AddMinutes(-5), DateTimeOffset.UtcNow.AddHours(1));
        byte[] pfx = generated.Export(X509ContentType.Pfx);
        try { return new X509Certificate2(pfx, (string?)null, X509KeyStorageFlags.UserKeySet); }
        finally { CryptographicOperations.ZeroMemory(pfx); }
#endif
    }

    public MobileEnrollmentEnvelope EnrollMobile(MobileEnrollmentRequest phone, InternetSettings relay,
        DateTimeOffset now, bool receiveOnly)
    {
        RequireController();
        if (!relay.IsProtected || relay != InternetSettings.Load(root))
            throw new UnauthorizedAccessException("Phone pairing requires the current private network.");
#if RD_NATIVE_DESKTOP
        return NativeMobileIdentity.Enroll(root, phone, relay, now, receiveOnly ? null : PhoneComputers(), receiveOnly, trustedPublicKey);
#else
        using var authority = Open();
        var profile = new { relay.RelayUrl, relay.GroupId };
        var envelope = MobileEnrollment.Create(phone, authority, profile, relay.GroupId, now,
            receiveOnly ? null : PhoneComputers(), receiveOnly);
        // Saved addresses are optional. A large fleet can still sync from the private roster.
        if (!receiveOnly && JsonSerializer.SerializeToUtf8Bytes(envelope, Json.Options).Length > MobileEnrollment.MaximumBytes)
            return MobileEnrollment.Create(phone, authority, profile, relay.GroupId, now, receiveOnly: false);
        return envelope;
#endif
    }

    private MobileComputer[] PhoneComputers()
    {
        var saved = new FleetComputerStore(root).Load();
        return saved.Where(device => !device.Peer.IsAndroid && PairingExchange.ValidHash(device.Peer.Fingerprint))
            .Select(device =>
            {
                var peer = device.Peer;
                var direct = device.KnownDirectAddress;
                var wan = DeviceWanAddress.Load(root, peer.Fingerprint);
                var wake = DeviceWakeSettings.Load(root, peer.Fingerprint);
                string invitation = peer.SupportId.Length > 0 ? InternetSettings.SessionId(peer.SupportId) : "";
                return new MobileComputer(peer.Name, peer.Fingerprint, direct?.Host ?? "", direct?.Port ?? 45832, invitation,
                    wan?.Host ?? "", wan?.Port ?? 45832,
                    wake == null ? null : new MobileWakeSettings(wake.MacAddress, wake.Destination, wake.Port));
            }).ToArray();
    }

    // Existing duplex streams must lose authority too, even while no new RPC is sent.
    public async void WatchAuthority(Stream stream, ControllerAccess access, string fingerprint)
    {
        try
        {
            while (stream.CanRead)
            {
                if (!IsAdmin) { stream.Dispose(); return; }
                await access.RequireAsync(root, fingerprint, CancellationToken.None).ConfigureAwait(false);
                await Task.Delay(500).ConfigureAwait(false);
            }
        }
        catch (Exception) { try { stream.Dispose(); } catch (IOException) { } }
    }

    internal static bool IsControllerCertificate(X509Certificate? certificate,
        string trustedPublicKey = UpdateAdminProof.TrustedPublicKey)
    {
        if (certificate == null) return false;
        try
        {
#if RD_NATIVE_DESKTOP
            return UpdateAdminProof.Query(4, new { certificate = certificate.GetRawCertData(), trusted = trustedPublicKey })[0] == 1;
#else
            using var parsed = new X509Certificate2(certificate);
            using var key = parsed.GetECDsaPublicKey();
            return key != null && parsed.NotBefore.ToUniversalTime() <= DateTime.UtcNow &&
                parsed.NotAfter.ToUniversalTime() > DateTime.UtcNow &&
                Convert.ToBase64String(key.ExportSubjectPublicKeyInfo()) == trustedPublicKey;
#endif
        }
        catch (CryptographicException) { return false; }
    }

    public void Export(string path, string password)
    {
#if RD_NATIVE_DESKTOP
        var metadata = JsonSerializer.SerializeToUtf8Bytes(new
        {
            root = Path.GetFullPath(root), trusted = trustedPublicKey, id = Guid.NewGuid().ToString("N"),
            settings = InternetSettings.Load(root)
        }, Json.Options);
        File.WriteAllBytes(path, ProtectedSetup.Run(3, metadata, [], password));
#else
        using var key = Open();
        byte[] privateKey = key.ExportPkcs8PrivateKey();
        byte[] plain = JsonSerializer.SerializeToUtf8Bytes(new Recovery(RecoveryKind,
            Convert.ToBase64String(privateKey), InternetSettings.Load(root)), Json.Options);
        try
        {
            var envelope = ProtectedSetup.Seal(plain, password, Guid.NewGuid().ToString("N"));
            File.WriteAllBytes(path, JsonSerializer.SerializeToUtf8Bytes(envelope, Json.Options));
        }
        finally { CryptographicOperations.ZeroMemory(privateKey); CryptographicOperations.ZeroMemory(plain); }
#endif
    }

#if RD_NATIVE_DESKTOP
    private delegate int Prompt(byte[] input, nuint length, NativeSecurity.Emit publish);

    internal bool ActivatePending()
    {
        int Publish(nint data, nuint length)
        {
            if (data == 0 || length is 0 or > 65536) return 0;
            byte[] bytes = new byte[(int)length];
            try
            {
                System.Runtime.InteropServices.Marshal.Copy(data, bytes, 0, bytes.Length);
                var recovery = JsonSerializer.Deserialize<Recovery>(bytes, Json.Options) ?? throw new InvalidDataException();
                CommitRecovery(recovery.Settings, () => Vault.SaveProtected(KeyPath, recovery.ProtectedKey));
                return 1;
            }
            catch { return 0; }
            finally { CryptographicOperations.ZeroMemory(bytes); }
        }
        var input = JsonSerializer.SerializeToUtf8Bytes(new
        {
            root = Path.GetFullPath(root), trusted = trustedPublicKey, dark = AppTheme.Dark,
            title = UiText.AdminSetupTitle, help = UiText.AdminSetupHelp, label = UiText.SecurityPassphrase,
            button = UiText.ActivateAdmin, rejected = UiText.AdminCredentialRejected
        }, Json.Options);
        return NativeSecurity.Export<Prompt>("rd_admin_setup")(input, (nuint)input.Length, Publish) == 1;
    }
#else
    internal void ActivatePending(string password)
    {
        Restore(PendingPath, password);
        File.Delete(PendingPath);
    }

    public void Restore(string path, string password)
    {
        if (new FileInfo(path).Length > ProtectedSetup.MaximumBytes) throw new InvalidDataException("Invalid admin recovery file.");
        byte[] plain = ProtectedSetup.Read(File.ReadAllBytes(path)).Open(password);
        byte[]? privateKey = null;
        try
        {
            var recovery = JsonSerializer.Deserialize<Recovery>(plain, Json.Options);
            if (recovery?.Kind != RecoveryKind) throw new InvalidDataException("This file does not contain admin recovery access.");
            privateKey = Convert.FromBase64String(recovery.PrivateKey);
            using var key = ReadKey(privateKey);
            CommitRecovery(recovery.Settings, () => Vault.Save(KeyPath, privateKey));
        }
        finally
        {
            CryptographicOperations.ZeroMemory(plain);
            if (privateKey != null) CryptographicOperations.ZeroMemory(privateKey);
        }
    }
#endif

    private void CommitRecovery(InternetSettings? settings, Action saveKey)
    {
        _ = settings?.WithoutSecrets();
        string pendingSetup = new SecurityMigrationStore(root).PendingSetupPath;
        bool completedSetup = settings?.SecurityId.Length > 0 && File.Exists(pendingSetup) &&
            ProtectedSetup.Read(File.ReadAllBytes(pendingSetup)).ProfileId == settings.SecurityId;
        // Authenticate and validate the entire recovery before changing saved access.
        if (!IsAdmin) AdminMaintenancePreference.Save(root, false);
        settings?.Save(root);
        saveKey();
        if (completedSetup) File.Delete(pendingSetup);
    }

#if !RD_NATIVE_DESKTOP
    public void Import(string path)
    {
        if (IsAdmin) return; // Reinstallation keeps the existing authority.
        if (new FileInfo(path).Length > ProtectedSetup.MaximumBytes) throw new InvalidDataException("Invalid admin credential.");
        byte[] bytes = File.ReadAllBytes(path);
        _ = ProtectedSetup.Read(bytes);
        Directory.CreateDirectory(root);
        File.WriteAllBytes(PendingPath, bytes);
    }

    public bool Disable()
    {
        bool changed = File.Exists(KeyPath) || File.Exists(PendingPath);
        File.Delete(KeyPath);
        File.Delete(PendingPath);
        return changed;
    }
#endif
}
