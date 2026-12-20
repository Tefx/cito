struct DirectoryQueryState {
    var synchronized = false
    var owner: Companion.DiagnosticOwner?
    var attempt = DirectoryQueryAttempt()
    var coverage: DirectoryCoverage?
    var notice: Companion.Diagnostic?
}
