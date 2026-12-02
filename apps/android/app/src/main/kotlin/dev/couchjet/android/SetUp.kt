package dev.couchjet.android

import android.annotation.SuppressLint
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
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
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
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.SheetValue
import androidx.compose.material3.rememberBottomSheetState
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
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
import uniffi.rp_ffi.pairConsole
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

    suspend fun finishSignIn(context: Context, redirect: String) {
        KeystoreTokenStore(context).reopen()
        val account = withContext(Dispatchers.IO) { psnSignIn(redirect) }
        prefs(context).edit().putString("accountId", account.accountId).putString("onlineId", account.onlineId).apply()
        accountChanged()
    }

    /** Bumped on every sign-in and sign-out, so Home asks PlayStation Network for the account's consoles again. */
    var accountVersion by mutableIntStateOf(0)
        private set

    private fun accountChanged() {
        accountVersion++
    }

    /** Registers with the console and saves its keys. Takes up to about 10 s. */
    suspend fun pair(context: Context, address: String, pin: String) {
        val account = accountId(context) ?: throw NotSignedIn()
        val dir = File(context.filesDir, "keys").apply { mkdirs() }.absolutePath
        withContext(Dispatchers.IO) { pairConsole(address, pin, account, dir) }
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
@OptIn(ExperimentalMaterial3Api::class)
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
    // The sheet can't be swiped away while pairing; hiding it would leave the pair running unseen.
    val busyNow by rememberUpdatedState(busy)
    val sheetState = rememberBottomSheetState(
        SheetValue.Hidden,
        setOf(SheetValue.Hidden, SheetValue.Expanded),
        confirmValueChange = { it != SheetValue.Hidden || !busyNow },
    )

    Sheet(onDismissRequest = { if (!busy) close() }, sheetState = sheetState) {
        Column(Modifier.padding(horizontal = Layout.gutter).padding(bottom = 28.dp).imePadding()) {
            Text("Set Up ${console.name}", style = Type.screen.copy(fontSize = 26.sp))
            if (account == null) {
                Text(
                    "Step 1 of 2. Sign in to PlayStation Network so your PlayStation knows ${context.thisDevice} is yours. " +
                        "Your password goes to Sony, not to Couchjet. Then you’ll type a code from " +
                        (if (context.isTv) "your PlayStation’s screen" else "your TV") + ", so stay near the console.",
                    style = Type.body, color = Tone.secondary, modifier = Modifier.padding(top = 8.dp),
                )
                Row(Modifier.fillMaxWidth().padding(top = 22.dp), horizontalArrangement = Arrangement.End) {
                    QuietButton("Cancel", close)
                    Spacer(Modifier.width(8.dp))
                    PrimaryButton("Sign In", { signingIn = true })
                }
            } else {
                val submit = {
                    if (code.length == 8 && !busy) {
                        busy = true
                        error = null
                        scope.launch {
                            try {
                                // Rust finishes and saves the keys even if the sheet goes away, so
                                // the app records it either way.
                                withContext(NonCancellable) {
                                    Pairing.pair(context, console.address, code)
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
                    (if (console.state == ConsoleState.Resting) "Turn on ${console.name} first. " else "") +
                        if (console.isPs5) "On your PlayStation 5, go to Settings ›\u00A0System ›\u00A0Remote Play ›\u00A0Pair Device (Link Device on older system software). Type the 8-digit code you see on your TV."
                        else "On your PlayStation 4, go to Settings ›\u00A0Remote Play Connection Settings ›\u00A0Add Device. Type the 8-digit code you see on your TV.",
                    style = Type.body, color = Tone.secondary, modifier = Modifier.padding(top = 8.dp),
                )
                LaunchedEffect(codeState) { snapshotFlow { codeState.text.toString() }.collect { if (it.isNotEmpty()) error = null } }
                CodeField(codeState, enabled = !busy, onDone = { submit() })
                error?.let { Text(it, style = Type.body, color = Tone.danger, modifier = Modifier.padding(top = 10.dp)) }
                QuietButton(
                    "Use a different PlayStation Network account",
                    {
                        if (!busy) {
                            Pairing.signOut(context)
                            account = null
                            error = null
                        }
                    },
                    modifier = Modifier.padding(top = 6.dp),
                )
                Row(
                    Modifier.fillMaxWidth().padding(top = 12.dp),
                    horizontalArrangement = Arrangement.End,
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    QuietButton("Cancel", { if (!busy) close() })
                    Spacer(Modifier.width(8.dp))
                    PrimaryButton(if (busy) "Setting Up…" else "Set Up", { submit() }, enabled = code.length == 8 && !busy)
                }
            }
        }
    }

    if (signingIn) {
        SignInDialog(
            onSignedIn = {
                account = Pairing.accountId(context)
                signingIn = false
            },
            close = { signingIn = false },
        )
    }
}

/** Eight digits, shown as two groups of four, the way the console shows them. */
@Composable
private fun CodeField(state: TextFieldState, enabled: Boolean, onDone: () -> Unit) {
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { runCatching { focus.requestFocus() } }
    OutlinedTextField(
        state = state,
        enabled = enabled,
        lineLimits = TextFieldLineLimits.SingleLine,
        inputTransformation = DigitsOnly.maxLengthTrim(8),
        outputTransformation = { if (length > 4) insert(4, " ") },
        placeholder = { Text("0000 0000", style = codeStyle, textAlign = TextAlign.Center, modifier = Modifier.fillMaxWidth()) },
        textStyle = codeStyle.copy(textAlign = TextAlign.Center),
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.NumberPassword, imeAction = ImeAction.Done),
        onKeyboardAction = { onDone() },
        shape = RoundedCornerShape(14.dp),
        colors = OutlinedTextFieldDefaults.colors(
            focusedBorderColor = Tone.primary.copy(alpha = 0.6f),
            unfocusedBorderColor = Tone.primary.copy(alpha = 0.18f),
            cursorColor = Tone.primary,
        ),
        modifier = Modifier.fillMaxWidth().padding(top = 18.dp).focusRequester(focus),
    )
}

private val codeStyle = Type.screen.copy(fontFamily = FontFamily.Monospace, fontWeight = FontWeight.SemiBold, fontSize = 30.sp, letterSpacing = 4.sp)

private object DigitsOnly : InputTransformation {
    override fun TextFieldBuffer.transformInput() {
        val digits = asCharSequence().filter(Char::isDigit)
        if (digits.length != length) replace(0, length, digits)
    }
}

/**
 * Sony's sign-in page in a web view. When Sony sends the browser to the Remote Play redirect
 * URL, the view stops there and hands that URL (with `?code=`) to Rust. The password goes to
 * Sony only; cookies and storage are cleared when the dialog closes.
 */
@SuppressLint("SetJavaScriptEnabled")
@Composable
fun SignInDialog(onSignedIn: () -> Unit, close: () -> Unit) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var finishing by remember { mutableStateOf(false) }
    var error by remember { mutableStateOf<String?>(null) }
    var attempt by remember { mutableIntStateOf(0) }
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
                Pairing.finishSignIn(context, redirect)
                onSignedIn()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Throwable) {
                error = Pairing.problem(context, e)
            } finally {
                finishing = false
            }
        }
    }

    Dialog(onDismissRequest = close, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        Column(Modifier.fillMaxSize().background(Tone.raised).windowInsetsPadding(Layout.safe)) {
            Row(
                Modifier.fillMaxWidth().padding(start = Layout.gutter, end = 12.dp, top = 6.dp, bottom = 6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text("Sign in to PlayStation Network", style = Type.headline, modifier = Modifier.weight(1f))
                QuietButton("Cancel", close)
            }
            Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                if (error == null && !finishing) {
                    key(attempt) {
                        AndroidView(
                            modifier = Modifier.fillMaxSize(),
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
                if (finishing) {
                    Column(horizontalAlignment = Alignment.CenterHorizontally) {
                        CircularProgressIndicator(Modifier.size(22.dp), color = Tone.primary, strokeWidth = 2.dp)
                        Text("Finishing sign-in…", style = Type.body, color = Tone.secondary, modifier = Modifier.padding(top = 12.dp))
                    }
                }
                error?.let { e ->
                    Column(Modifier.padding(32.dp), horizontalAlignment = Alignment.CenterHorizontally) {
                        Text(e, style = Type.body, color = Tone.primary, textAlign = TextAlign.Center)
                        PrimaryButton("Try Again", {
                            error = null
                            attempt++
                        }, modifier = Modifier.padding(top = 18.dp))
                    }
                }
            }
        }
    }
}

private fun clearWebData() {
    CookieManager.getInstance().apply {
        removeAllCookies(null)
        flush()
    }
    WebStorage.getInstance().deleteAllData()
}
