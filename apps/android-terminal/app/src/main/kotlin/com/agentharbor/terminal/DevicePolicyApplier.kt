// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

package com.agentharbor.terminal

import android.app.admin.DevicePolicyManager
import android.app.admin.SystemUpdatePolicy
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.BatteryManager
import android.provider.Settings
import com.agentharbor.terminal.core.DevicePolicyPlan
import com.agentharbor.terminal.core.LockTaskFeature

/**
 * Applies the core module's DevicePolicyPlan through DevicePolicyManager. Does
 * nothing unless this app is the Device Owner, so the app is harmless when
 * installed anywhere else.
 */
class DevicePolicyApplier(private val context: Context) {
    private val dpm = context.getSystemService(DevicePolicyManager::class.java)
    private val admin: ComponentName = TerminalAdminReceiver.component(context)

    val isDeviceOwner: Boolean get() = dpm.isDeviceOwnerApp(context.packageName)

    fun apply(plan: DevicePolicyPlan) {
        if (!isDeviceOwner) return
        dpm.setLockTaskPackages(admin, plan.lockTaskPackages.toTypedArray())
        dpm.setLockTaskFeatures(admin, plan.lockTaskFeatures.fold(DevicePolicyManager.LOCK_TASK_FEATURE_NONE) { acc, f ->
            acc or when (f) {
                LockTaskFeature.GLOBAL_ACTIONS -> DevicePolicyManager.LOCK_TASK_FEATURE_GLOBAL_ACTIONS
            }
        })
        if (plan.persistentHomeActivity) {
            val home = IntentFilter(Intent.ACTION_MAIN).apply {
                addCategory(Intent.CATEGORY_HOME)
                addCategory(Intent.CATEGORY_DEFAULT)
            }
            dpm.addPersistentPreferredActivity(admin, home, ComponentName(context, HomeActivity::class.java))
        }
        if (plan.stayOnWhilePluggedIn) {
            val all = BatteryManager.BATTERY_PLUGGED_AC or BatteryManager.BATTERY_PLUGGED_USB or BatteryManager.BATTERY_PLUGGED_WIRELESS
            dpm.setGlobalSetting(admin, Settings.Global.STAY_ON_WHILE_PLUGGED_IN, all.toString())
        }
        for (restriction in plan.userRestrictions) dpm.addUserRestriction(admin, restriction)
        dpm.setSystemUpdatePolicy(admin, SystemUpdatePolicy.createWindowedInstallPolicy(plan.updateWindow.startMinute, plan.updateWindow.endMinute))
    }
}
