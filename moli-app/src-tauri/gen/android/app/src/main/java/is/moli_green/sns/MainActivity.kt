package `is`.moli_green.sns

import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.net.Uri
import android.os.Bundle
import android.view.View
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  companion object {
    @Volatile
    private var appContext: Context? = null

    @JvmStatic
    fun openExternalUrl(url: String): Boolean {
      val ctx = appContext ?: return false
      return try {
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
          addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        ctx.startActivity(intent)
        true
      } catch (_: Exception) {
        false
      }
    }
  }

  private external fun initVeilidAndroid(context: Context)

  override fun onCreate(savedInstanceState: Bundle?) {
    appContext = applicationContext
    System.loadLibrary("moli_app_lib")
    initVeilidAndroid(applicationContext)
    enableEdgeToEdge(
      statusBarStyle = SystemBarStyle.dark(Color.parseColor("#0f1115")),
      navigationBarStyle = SystemBarStyle.dark(Color.parseColor("#181b22"))
    )
    super.onCreate(savedInstanceState)

    val root = findViewById<View>(android.R.id.content)
    root.setBackgroundColor(Color.parseColor("#0f1115"))
    ViewCompat.setOnApplyWindowInsetsListener(root) { v, insets ->
      val bars = insets.getInsets(
        WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
      )
      v.setPadding(bars.left, bars.top, bars.right, bars.bottom)
      insets
    }
  }
}
