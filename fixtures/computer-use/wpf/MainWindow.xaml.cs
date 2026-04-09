// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// WPF test fixture code-behind for computer-use accessibility testing (Windows).

using System.Windows;

namespace AgentHarbor.Fixture.Wpf
{
    public partial class MainWindow : Window
    {
        public MainWindow()
        {
            InitializeComponent();
        }

        private void LoginButton_Click(object sender, RoutedEventArgs e)
        {
            StatusText.Text = "Status: Logged in";
        }
    }
}
