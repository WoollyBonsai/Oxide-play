package com.oxideplay.client

import android.content.Intent
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.Surface
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import com.oxideplay.client.data.ConnectionRepository
import com.oxideplay.client.nativecore.OxideNative
import com.oxideplay.client.ui.HomeScreen
import com.oxideplay.client.ui.StreamActivity
import com.oxideplay.client.ui.theme.OxidePlayTheme

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        runCatching { OxideNative.ensureLoaded() }
        enableEdgeToEdge()

        val metrics = resources.displayMetrics
        val screenW = metrics.widthPixels
        val screenH = metrics.heightPixels

        setContent {
            val ctx = LocalContext.current
            val repo = remember { ConnectionRepository(ctx) }
            var profiles by remember { mutableStateOf(repo.loadProfiles()) }

            OxidePlayTheme {
                Surface(modifier = Modifier.fillMaxSize()) {
                    HomeScreen(
                        profiles = profiles,
                        screenW = screenW,
                        screenH = screenH,
                        onConnect = { profile ->
                            repo.markConnected(profile.id)
                            profiles = repo.loadProfiles()
                            startActivity(
                                Intent(this@MainActivity, StreamActivity::class.java)
                                    .putExtra(StreamActivity.EXTRA_PROFILE_ID, profile.id),
                            )
                        },
                        onSaveProfile = { saved ->
                            profiles = repo.upsertProfile(saved)
                        },
                        onDeleteProfile = { id ->
                            profiles = repo.deleteProfile(id)
                        },
                    )
                }
            }
        }
    }
}
