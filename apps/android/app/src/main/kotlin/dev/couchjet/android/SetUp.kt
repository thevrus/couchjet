package dev.couchjet.android

import android.annotation.SuppressLint
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.layout.offset
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import android.content.Context
import android.graphics.Bitmap
import android.util.Log
import android.webkit.CookieManager
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.input.InputMode
import androidx.compose.ui.platform.LocalInputModeManager
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.input.InputTransformation
import androidx.compose.foundation.text.input.TextFieldBuffer
import androidx.compose.foundation.text.input.TextFieldLineLimits
import androidx.compose.foundation.text.input.TextFieldState
import androidx.compose.foundation.text.input.clearText
import androidx.compose.foundation.text.input.insert
import androidx.compose.foundation.text.input.maxLengthTrim
import androidx.compose.foundation.text.input.rememberTextFieldState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.focusProperties
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import java.io.File
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.rp_ffi.PairingException
import uniffi.rp_ffi.PsnPairingException
import uniffi.rp_ffi.normalizeAccountId
import uniffi.rp_ffi.pairConsole
import uniffi.rp_ffi.pairConsolePsn
import uniffi.rp_ffi.psnLoginUrl
import uniffi.rp_ffi.psnRedirectUrl
import uniffi.rp_ffi.psnSignIn

/**
 * Glue between the setup sheet and `rp-ffi`'s pairing calls, as `Pairing.swift` on Apple. All
 * logic (sign-in exchange, registration, saving keys) is in Rust; this picks threads, paths
 * and wording. Keys land in `files/keys`, where the stream screen reads them; pairing never
 * overwrites a console's existing keys (Rust renames them to `.regist.bak`).
 */
object Pairing {
    private fun prefs(context: Context) = context.getSharedPreferences("psn", Context.MODE_PRIVATE)

    /** The PSN account ID registration needs. Not a secret, but personal: kept on this phone only. */
    fun accountId(context: Context): String? = prefs(context).getString("accountId", null)

    /** The PSN name shown as "Signed in as …". */
    fun onlineId(context: Context): String? = prefs(context).getString("onlineId", null)?.takeIf { it.isNotBlank() }

    /** Also drops the kept PSN sign-in: play over the internet stops until the next sign-in. */
    fun signOut(context: Context) {
        prefs(context).edit().clear().apply()
        KeystoreTokenStore(context).forget()
        accountChanged()
    }

    /**
     * Exchanges Sony's redirect for the account and remembers who signed in; throws when that
     * fails. False when the sign-in worked but couldn't be kept on this device (the keystore
     * refused): setup works, play over the internet will ask to sign in again. As on the Mac.
     */
    suspend fun finishSignIn(context: Context, redirect: String): Boolean {
        KeystoreTokenStore(context).reopen()
        val account = withContext(Dispatchers.IO) { psnSignIn(redirect) }
        prefs(context).edit().putString("accountId", account.accountId).putString("onlineId", account.onlineId).apply()
        accountChanged()
        if (!account.kept) Log.w("Couchjet", "sign-in not kept: the keystore refused")
        return account.kept
    }

    /** Bumped on every sign-in and sign-out, so Home asks PlayStation Network for the account's consoles again. */
    var accountVersion by mutableIntStateOf(0)
        private set

    private fun accountChanged() {
        accountVersion++
    }

    /** Where pairing keys live, created if missing; the stream screen reads the same place. */
    private fun keysDir(context: Context): String = File(context.filesDir, "keys").apply { mkdirs() }.absolutePath

    /**
     * Registers with the console and saves its keys. Takes up to about 10 s.
     * [localAccountId] is an ID typed for this setup only: it is not kept, and play over the
     * internet still needs a sign-in. Null uses the signed-in account.
     */
    suspend fun pair(context: Context, address: String, pin: String, localAccountId: String? = null) {
        val account = localAccountId ?: accountId(context) ?: throw NotSignedIn()
        val dir = keysDir(context)
        withContext(Dispatchers.IO) { pairConsole(address, pin, account, dir) }
    }

    /**
     * Registers with the console through the signed-in PlayStation account, no code from the TV,
     * and saves its keys where [pair] does. [internetId] is the account's id for the console
     * ([Console.internet]). Never replaces a saved pairing (Rust keeps the new keys aside), and
     * is tried once: never retried here. A few seconds, up to about two minutes.
     */
    suspend fun pairThroughAccount(context: Context, internetId: String) {
        val dir = keysDir(context)
        withContext(Dispatchers.IO) { pairConsolePsn(internetId, dir) }
    }

    /** Plain words for a failed setup through the account; the type goes to the log only. */
    fun accountProblem(context: Context, e: Throwable): String {
        Log.w("Couchjet", "account setup failed: ${e.javaClass.simpleName}")
        return accountProblemText(e, context.thisDevice)
    }

    /** Plain words for what went wrong; the technical detail goes to the log only. */
    fun problem(context: Context, e: Throwable): String {
        Log.w("Couchjet", "pairing failed: ${e.javaClass.simpleName}")
        return when (e) {
            is NotSignedIn -> "Sign in to PlayStation Network first."
            is PairingException.Unreachable -> "Your PlayStation didn’t answer. Make sure it’s on and on the same network as ${context.thisDevice}."
            is PairingException.PinScreenNotOpen -> "The code screen on your PlayStation closed. Open it again and type the new code."
            is PairingException.WrongPin -> "That code didn’t match. Check the TV and try again."
            is PairingException.Timeout -> "Your PlayStation stopped answering partway through. Try again."
            is PairingException.SignIn -> "Signing in to PlayStation Network didn’t work. Try again."
            else -> "Setup didn’t finish. Try again with a new code. If it keeps failing, restart your PlayStation."
        }
    }
}

class NotSignedIn : Exception("not signed in")

/** The Mac's words for each way setup through the account can fail. Most point to the code. */
fun accountProblemText(e: Throwable, device: String): String = when (e) {
    is PsnPairingException.AlreadyPaired -> "A PlayStation with this name is already set up on $device. Nothing was changed. To set it up again, use a code from your TV."
    is PsnPairingException.AlreadyRunning -> "Setup through your account is still running. Wait a moment, then try again."
    is PsnPairingException.NotLinked -> "This PlayStation isn’t linked to your PlayStation Network account anymore. Use a code from your TV instead."
    is PsnPairingException.RemotePlayOff -> "Remote Play is off on this PlayStation. Turn it on in Settings › System › Remote Play, then try again."
    is PsnPairingException.SignInNeeded -> "Sign in to PlayStation Network again, or use a code from your TV instead."
    is PsnPairingException.Unreachable, is PsnPairingException.NoPath ->
        "Your PlayStation didn’t answer. Make sure it’s on or in rest mode, then try again, or use a code from your TV."
    is PsnPairingException.NotSaved -> "Your PlayStation answered, but setup couldn’t be saved on $device. Use a code from your TV instead."
    else -> "Setup through your account didn’t finish. Try again, or use a code from your TV instead."
}

/** HTTPS on sony.com, playstation.com or sonyentertainmentnetwork.com, or a subdomain of one. */
fun isSonyPage(url: android.net.Uri): Boolean = isSonyHost(url.scheme, url.host)

fun isSonyHost(scheme: String?, host: String?): Boolean {
    if (scheme != "https" || host == null) return false
    val h = host.lowercase().trimEnd('.')
    return SONY_DOMAINS.any { h == it || h.endsWith(".$it") }
}

private val SONY_DOMAINS = listOf("sony.com", "playstation.com", "sonyentertainmentnetwork.com")

/**
 * True when [url] is Sony's redirect to [prefix]: the prefix followed by the query, a fragment
 * or nothing, so a longer path that merely starts the same way is not taken for it.
 */
fun isSignInRedirect(url: String?, prefix: String): Boolean {
    if (url == null || !url.startsWith(prefix)) return false
    val rest = url.substring(prefix.length)
    return rest.isEmpty() || rest[0] == '?' || rest[0] == '#'
}

/** Two steps, as on the Mac: sign in to PSN once, then the 8-digit code from the TV. */
@Composable
fun SetUpSheet(console: Console, onPaired: () -> Unit, close: () -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var account by remember { mutableStateOf(Pairing.accountId(context)) }
    var signingIn by remember { mutableStateOf(false) }
    val codeState = rememberTextFieldState()
    val code = codeState.text.toString()
    var busy by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    // The person chose the code from the TV over setup through the account.
    var usesCode by remember { mutableStateOf(false) }
    // A typed account ID for this setup only. It is not kept as a sign-in.
    var manualMode by remember { mutableStateOf(false) }
    val manualState = rememberTextFieldState()
    val manualId = manualState.text.toString()
    val localAccountId = if (manualMode) normalizeAccountId(manualId) else null
    // The sheet can't be closed while pairing; hiding it would leave the pair running unseen.
    Sheet(onDismissRequest = close, dismissible = !busy) {
        // Apple's form sheet: title, instructions, one field, a status line, then Cancel and the action.
        Column(Modifier.padding(horizontal = Layout.sheet).padding(bottom = Layout.sheet).imePadding()) {
            Text("Set Up ${console.name}", style = Type.title2)
            if (account == null && !manualMode) {
                Text(
                    "Step 1 of 2. Sign in to PlayStation Network so your PlayStation knows ${context.thisDevice} is yours. " +
                        "Your password goes to Sony, not to Couchjet. Then you’ll type a code from " +
                        (if (context.isTv) "your PlayStation’s screen" else "your TV") + ", so stay near the console.",
                    style = Type.body, color = Tone.secondary, modifier = Modifier.padding(top = Space.Item),
                )
                // A remote or controller starts on Sign In, the Mac's default button.
                val primary = remember { FocusRequester() }
                val keys = LocalInputModeManager.current.inputMode == InputMode.Keyboard
                LaunchedEffect(Unit) { if (keys) runCatching { primary.requestFocus() } }
                QuietButton(
                    "Enter a PSN account ID",
                    { manualMode = true },
                    modifier = Modifier.padding(top = Space.Related).offset(x = -QuietPad),
                    prominent = true,
                )
                FormStatus(null, top = Space.None)
                FormActions(onCancel = close) {
                    PrimaryButton("Sign In", { signingIn = true }, modifier = Modifier.focusRequester(primary), size = ControlSize.Large)
                }
            } else if (account != null && console.canPairThroughAccount && !usesCode) {
                // The default where it can work: no code from the TV. One try per press, never
                // retried on its own (each registration may add this device on the console again).
                val internetId = console.internet?.id
                val submit = {
                    if (!busy && internetId != null) {
                        busy = true
                        error = null
                        scope.launch {
                            try {
                                // Rust finishes and saves the keys even if the sheet goes away.
                                withContext(NonCancellable) {
                                    Pairing.pairThroughAccount(context, internetId)
                                    onPaired()
                                }
                                close()
                            } catch (e: CancellationException) {
                                throw e
                            } catch (e: Throwable) {
                                error = Pairing.accountProblem(context, e)
                            } finally {
                                busy = false
                            }
                        }
                    }
                }
                Text(
                    "${console.name} is linked to your PlayStation Network account, so ${context.thisDevice} can set it up " +
                        "without a code from your TV. Keep it on or in rest mode. It can take up to two minutes.",
                    style = Type.body, color = Tone.secondary, modifier = Modifier.padding(top = Space.Item),
                )
                val primary = remember { FocusRequester() }
                val keys = LocalInputModeManager.current.inputMode == InputMode.Keyboard
                LaunchedEffect(Unit) { if (keys) runCatching { primary.requestFocus() } }
                QuietButton(
                    "Use a code from your TV instead",
                    {
                        usesCode = true
                        error = null
                    },
                    modifier = Modifier.padding(top = Space.Related).offset(x = -QuietPad),
                    prominent = true,
                    enabled = !busy,
                )
                FormStatus(error ?: if (busy) "Setting up through your account…" else null, error = error != null, top = Space.None)
                FormActions(onCancel = { if (!busy) close() }) {
                    PrimaryButton(
                        "Pair with your PlayStation account", { submit() },
                        modifier = Modifier.focusRequester(primary), size = ControlSize.Large, busy = busy,
                    )
                }
            } else {
                val idError = manualMode && manualId.isNotBlank() && localAccountId == null
                val submit = {
                    if (code.length == 8 && !busy && (!manualMode || localAccountId != null)) {
                        busy = true
                        error = null
                        scope.launch {
                            try {
                                // Rust finishes and saves the keys even if the sheet goes away, so
                                // the app records it either way. A typed ID is for this setup only.
                                withContext(NonCancellable) {
                                    Pairing.pair(context, console.address, code, localAccountId)
                                    onPaired()
                                }
                                close()
                            } catch (e: CancellationException) {
                                throw e
                            } catch (e: Throwable) {
                                error = Pairing.problem(context, e)
                                codeState.clearText()
                            } finally {
                                busy = false
                            }
                        }
                    }
                }
                Text(
                    // The code screen is in the console's own menus: a console at rest has to be woken first.
                    (if (manualMode) "This only sets ${console.name} up on ${context.thisDevice}. Type your PSN account ID, the Base64 value or the numeric user ID, not your online name or password. Play over the internet still needs a sign-in. " else "") +
                        (if (console.state == ConsoleState.Resting) "Turn on ${console.name} first. " else "") +
                        if (console.isPs5) "On your PlayStation 5, go to Settings ›\u00A0System ›\u00A0Remote Play ›\u00A0Pair Device (Link Device on older system software). Type the 8-digit code you see on your TV."
                        else "On your PlayStation 4, go to Settings ›\u00A0Remote Play Connection Settings ›\u00A0Add Device. Type the 8-digit code you see on your TV.",
                    style = Type.body, color = Tone.secondary, modifier = Modifier.padding(top = Space.Item),
                )
                LaunchedEffect(codeState) { snapshotFlow { codeState.text.toString() }.collect { if (it.isNotEmpty()) error = null } }
                if (manualMode) AccountIdField(manualState, busy)
                // Under the account ID, a second field of the same form: closer than the gap below the words.
                CodeField(codeState, busy = busy, takeFocus = !manualMode, top = if (manualMode) Space.Related else Space.Group, onDone = { submit() })
                // Under the field it belongs to, pulled left so its first word lines up with the text above.
                // Disabled while pairing, it keeps the remote's focus if it had it.
                QuietButton(
                    if (manualMode) "Use PlayStation Network sign-in instead" else "Use a different PlayStation Network account",
                    {
                        if (!busy) {
                            if (manualMode) {
                                manualMode = false
                                manualState.clearText()
                            } else {
                                Pairing.signOut(context)
                                account = null
                            }
                            codeState.clearText()
                            error = null
                        }
                    },
                    modifier = Modifier.offset(x = -QuietPad),
                    prominent = true,
                    enabled = !busy,
                )
                // The quiet button above carries its own padding, which is the gap here.
                FormStatus(
                    error ?: if (idError) "That isn’t a PSN account ID. Use the Base64 value or the numeric user ID." else null,
                    error = error != null || idError,
                    top = Space.None,
                )
                FormActions(onCancel = { if (!busy) close() }) {
                    // A spinner in place of the label while it works, as on the Mac.
                    PrimaryButton(
                        "Set Up", { submit() },
                        enabled = code.length == 8 && (!manualMode || localAccountId != null),
                        size = ControlSize.Large, busy = busy,
                    )
                }
            }
        }
    }

    if (signingIn) {
        // Read again either way: a sign-in that wasn't kept still signed in, and setup goes on to the code.
        val done = {
            account = Pairing.accountId(context)
            signingIn = false
        }
        SignInDialog(onSignedIn = done, close = done)
    }
}

/**
 * Eight digits, shown as two groups of four, the way the console shows them, on the app's plain
 * field. While pairing ([busy]) it can't be typed in, and still holds the remote's focus if it had it.
 */
/** The Base64 account ID or the numeric user ID. While pairing it stays, but can't be typed in. */
@Composable
private fun AccountIdField(state: TextFieldState, busy: Boolean) {
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { runCatching { focus.requestFocus() } }
    val style = Type.body.copy(color = if (busy) Tone.secondary else Tone.primary, textAlign = TextAlign.Center)
    BasicTextField(
        state = state,
        readOnly = busy,
        lineLimits = TextFieldLineLimits.SingleLine,
        inputTransformation = {
            val kept = asCharSequence().filter { it in 'A'..'Z' || it in 'a'..'z' || it in '0'..'9' || it == '+' || it == '/' || it == '=' }
            if (kept.length != length) replace(0, length, kept)
        },
        textStyle = style,
        cursorBrush = SolidColor(Tone.primary),
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Ascii, imeAction = ImeAction.Next),
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = Space.Group)
            .focusRequester(focus)
            .field()
            .padding(vertical = Space.Related)
            .semantics { contentDescription = "PSN account ID" },
        decorator = { inner ->
            Box(contentAlignment = Alignment.Center) {
                if (state.text.isEmpty()) Text("Account ID", style = style, color = Tone.faint)
                inner()
            }
        },
    )
}

/**
 * Eight digits, shown as two groups of four, the way the console shows them, on the app's plain
 * field. While pairing ([busy]) it can't be typed in, and still holds the remote's focus if it had it.
 * [takeFocus] is false when the account-ID field above should start with the remote.
 */
@Composable
private fun CodeField(state: TextFieldState, busy: Boolean, takeFocus: Boolean = true, top: Dp = Space.Group, onDone: () -> Unit) {
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { if (takeFocus) runCatching { focus.requestFocus() } }
    val style = Type.code.copy(color = if (busy) Tone.secondary else Tone.primary, textAlign = TextAlign.Center)
    BasicTextField(
        state = state,
        readOnly = busy,
        lineLimits = TextFieldLineLimits.SingleLine,
        inputTransformation = DigitsOnly.maxLengthTrim(8),
        outputTransformation = { if (length > 4) insert(4, " ") },
        textStyle = style,
        cursorBrush = SolidColor(Tone.primary),
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.NumberPassword, imeAction = ImeAction.Done),
        onKeyboardAction = { onDone() },
        modifier = Modifier
            .fillMaxWidth()
            .padding(top = top)
            .then(if (takeFocus) Modifier.focusRequester(focus) else Modifier)
            .field()
            .padding(vertical = Space.Related)
            .semantics { contentDescription = "8-digit code" },
        decorator = { inner ->
            Box(contentAlignment = Alignment.Center) {
                if (state.text.isEmpty()) Text("0000 0000", style = style, color = Tone.faint)
                inner()
            }
        },
    )
}

private object DigitsOnly : InputTransformation {
    override fun TextFieldBuffer.transformInput() {
        val digits = asCharSequence().filter(Char::isDigit)
        if (digits.length != length) replace(0, length, digits)
    }
}

/** What the sign-in dialog shows over Sony's page, in the Mac's order of precedence. */
enum class SignInView { Loading, Page, Finishing, NotKept, Failed }

fun signInView(loaded: Boolean, finishing: Boolean, notKept: Boolean, failed: Boolean): SignInView = when {
    finishing -> SignInView.Finishing
    notKept -> SignInView.NotKept
    failed -> SignInView.Failed
    !loaded -> SignInView.Loading
    else -> SignInView.Page
}

/** Said when the sign-in worked but couldn't be kept, before the dialog closes. The Mac's words. */
fun notKeptMessage(device: String): String =
    "You’re signed in, and setting up a PlayStation works. Playing over the internet needs the sign-in kept on $device, and that didn’t work. Signing in again may fix it."

/**
 * Sony's sign-in page in a web view. When Sony sends the browser to the Remote Play redirect
 * URL, the view stops there and hands that URL (with `?code=`) to Rust. The password goes to
 * Sony only; cookies and storage are cleared when the dialog closes.
 *
 * [onSignedIn] runs only for a sign-in that was kept. One that wasn't says so first, and its OK
 * runs [close]: whatever waits on a kept sign-in would only fail the same way.
 */
@SuppressLint("SetJavaScriptEnabled")
@Composable
fun SignInDialog(onSignedIn: () -> Unit, close: () -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var finishing by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    var attempt by remember { mutableIntStateOf(0) }
    /** Sony's page finished its first load; until then it is blank, and a spinner shows. */
    var loaded by remember { mutableStateOf(false) }
    var notKept by remember { mutableStateOf(false) }
    val redirectPrefix = remember { psnRedirectUrl() }

    // Nothing from a sign-in outlives it: cleared before loading too, in case the app was
    // killed mid sign-in last time and onDispose never ran.
    DisposableEffect(Unit) {
        clearWebData()
        onDispose { clearWebData() }
    }

    fun finish(redirect: String) {
        if (finishing) return
        finishing = true
        scope.launch {
            try {
                if (Pairing.finishSignIn(context, redirect)) onSignedIn() else notKept = true
            } catch (e: CancellationException) {
                throw e
            } catch (e: Throwable) {
                error = Pairing.problem(context, e)
            } finally {
                finishing = false
            }
        }
    }

    val view = signInView(loaded, finishing, notKept, error != null)
    // Sony's page fills a phone. Where there is room (a tablet, a TV) it is Apple's 480 by 640 sheet.
    // A phone on its side is wide but short: Sony's page keeps the whole screen there.
    val roomy = LocalConfiguration.current.let { it.screenWidthDp >= 600 && it.screenHeightDp >= 600 }
    Dialog(onDismissRequest = close, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Box(
            if (roomy) Modifier.fillMaxSize().windowInsetsPadding(Layout.safe).padding(Space.Group) else Modifier.fillMaxSize(),
            contentAlignment = Alignment.Center,
        ) {
        Column(
            if (roomy) Modifier.widthIn(max = 480.dp).heightIn(max = 640.dp).clip(RoundedCornerShape(Corner.panel)).background(Tone.raised)
            else Modifier.fillMaxSize().background(Tone.raised).windowInsetsPadding(Layout.safe),
        ) {
            Row(
                // Cancel carries its own padding, so the sheet's margin holds on both edges.
                Modifier.fillMaxWidth().padding(start = Layout.sheet, end = Layout.sheet - QuietPad),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Sign in to PlayStation Network", style = Type.headline, modifier = Modifier.weight(1f))
                QuietButton("Cancel", close)
            }
            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                if (view == SignInView.Loading || view == SignInView.Page) {
                    key(attempt) {
                        AndroidView(
                            // Blank (white) until Sony's page draws: hidden behind the spinner till then.
                            // Nor can a remote move into it: focus would vanish behind the spinner.
                            modifier = Modifier.fillMaxSize().alpha(if (view == SignInView.Page) 1f else 0f)
                                .focusProperties { canFocus = view == SignInView.Page },
                            factory = { ctx ->
                                WebView(ctx).apply {
                                    settings.javaScriptEnabled = true
                                    settings.domStorageEnabled = true
                                    // Sony's page needs nothing from the phone.
                                    settings.allowFileAccess = false
                                    settings.allowContentAccess = false
                                    settings.mixedContentMode = android.webkit.WebSettings.MIXED_CONTENT_NEVER_ALLOW
                                    webViewClient = object : WebViewClient() {
                                        var done = false

                                        fun caught(url: String?): Boolean {
                                            if (url == null || !isSignInRedirect(url, redirectPrefix)) return false
                                            if (!done) {
                                                done = true
                                                finish(url)
                                            }
                                            return true
                                        }

                                        // Also called for server redirects (request.isRedirect).
                                        // The page only goes to Sony's own sites: a page reached through a link
                                        // could otherwise load the redirect with someone else's code.
                                        override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest) =
                                            caught(request.url.toString()) || (request.isForMainFrame && !isSonyPage(request.url))

                                        override fun onPageStarted(view: WebView, url: String?, favicon: Bitmap?) {
                                            if (caught(url)) view.stopLoading()
                                        }

                                        override fun onPageFinished(view: WebView, url: String?) {
                                            if (!done) loaded = true
                                        }

                                        // A renderer that died (reclaimed in the background) must not take the app with it.
                                        override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                                            done = true
                                            error = "Sony’s sign-in page stopped. Try again."
                                            return true
                                        }

                                        override fun onReceivedError(view: WebView, request: WebResourceRequest, err: WebResourceError) {
                                            if (!request.isForMainFrame || done || caught(request.url.toString())) return
                                            done = true
                                            error = "Sony’s sign-in page didn’t load. Check your internet connection and try again."
                                        }
                                    }
                                    loadUrl(psnLoginUrl())
                                }
                            },
                            onRelease = {
                                it.clearCache(true)
                                it.clearFormData()
                                it.destroy()
                            },
                        )
                    }
                }
                when (view) {
                    SignInView.Loading -> Spinner(size = 22.dp)
                    SignInView.Finishing -> Column(horizontalAlignment = Alignment.CenterHorizontally) {
                        Spinner(size = 22.dp)
                        Text("Finishing sign-in…", style = Type.body, color = Tone.secondary, modifier = Modifier.padding(top = Space.Related))
                    }
                    SignInView.NotKept -> Answer(
                        title = "Couldn’t keep the sign-in",
                        message = notKeptMessage(context.thisDevice),
                        button = "OK",
                        onClick = close,
                    )
                    SignInView.Failed -> Answer(title = null, message = error.orEmpty(), button = "Try Again") {
                        error = null
                        loaded = false
                        attempt++
                    }
                    SignInView.Page -> {}
                }
            }
        }
        }
    }
}

/** A word in place of Sony's page, with the one button that moves on; a remote starts on it. */
@Composable
private fun Answer(title: String?, message: String, button: String, onClick: () -> Unit) {
    val focus = remember { FocusRequester() }
    val keys = LocalInputModeManager.current.inputMode == InputMode.Keyboard
    LaunchedEffect(Unit) { if (keys) runCatching { focus.requestFocus() } }
    Column(Modifier.padding(Layout.sheet).verticalScroll(rememberScrollState()), horizontalAlignment = Alignment.CenterHorizontally) {
        title?.let { Text(it, style = Type.title3, color = Tone.primary, textAlign = TextAlign.Center) }
        Text(
            message, style = Type.body, color = if (title == null) Tone.primary else Tone.secondary, textAlign = TextAlign.Center,
            modifier = Modifier.padding(top = if (title == null) Space.None else Space.Item),
        )
        PrimaryButton(button, onClick, modifier = Modifier.padding(top = Space.Related).focusRequester(focus), size = ControlSize.Large)
    }
}

private fun clearWebData() {
    CookieManager.getInstance().apply {
        removeAllCookies(null)
        flush()
    }
    WebStorage.getInstance().deleteAllData()
}
