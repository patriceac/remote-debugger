# Revision policy

Windows uses `Directory.Build.props` for the Release executable and installer. Android uses `rdVersion` in `mobile/gradle.properties` for both APKs. Increment the patch number on the platform receiving the fix or feature.

Record the version, SHA-256 hashes of the delivered artifacts and Git commit. Authenticated support can run between different builds when the receiver reports that the session is ready.
